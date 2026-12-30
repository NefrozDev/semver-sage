use std::{collections::HashMap, path::Path};

use semver_sage_core::{
    js::{JsRegex, group, trim, trim_end},
    re,
    retriever::SOURCE_PLACEHOLDER,
};

use super::{
    SourcePage, VersionSource,
    markdown_repo::{MarkdownRepo, github_blob_base, load_markdown_pages, read, without},
    snapshots::{CommitAt, snapshot_sources},
};
use crate::{
    chunker::{github_slug, kebab_slug},
    git::{commit_before, history_clone, latest_per_major, list_branches, list_release_tags},
};

const DOCS_REPO: &str = "nestjs/docs.nestjs.com";
/// Until February 2019 the docs were Angular templates: one component per page.
const HTML_PAGES: &str = "src/app/homepage/pages";

/// Majors older than the docs repo's branches: master just before the next major shipped (npm release
/// dates of @nestjs/core 5.0.0 … 10.0.0). The repo starts with Nest 4 (August 2017).
const MASTER_SNAPSHOTS: [(u32, &str); 6] =
    [(4, "2018-05-13"), (5, "2019-03-16"), (6, "2020-03-13"), (7, "2021-07-07"), (8, "2022-07-08"), (9, "2023-06-15")];

/// Past majors are cited on GitHub but keep the docs.nestjs.com route as their URL path, so their
/// chunks dedupe with the current major's: the citation links the source file instead.
fn github_source(reference: &str) -> String {
    github_blob_base(DOCS_REPO, reference) + SOURCE_PLACEHOLDER
}

/// Snapshot versions not already covered by a branch, cited on GitHub at their commit.
fn snapshot_versions(commit_at: CommitAt, branch_majors: &[u32]) -> anyhow::Result<Vec<VersionSource>> {
    let snapshots = MASTER_SNAPSHOTS.iter().filter(|(major, _)| !branch_majors.contains(major));
    snapshot_sources(snapshots.map(|(major, before)| (major.to_string(), *before)), commit_at, |version, sha| {
        let path = if version == "4" { HTML_PAGES } else { "content" };
        VersionSource::new(version, DOCS_REPO, sha, &[path], github_source(sha))
    })
}

/// Code samples of a page component: `get catsController() { return `...`; }`.
fn component_snippets(component_ts: &str) -> HashMap<String, String> {
    re!(r"get\s+(\w+)\(\)\s*\{\s*return\s*`([\s\S]*?)`;\s*\}")
        .captures_iter(component_ts)
        .map_while(Result::ok)
        .map(|c| {
            let code = re!(r"\\([`${}\\])").replace_all_with(group(&c, 2), |c| group(c, 1).to_owned());
            (group(&c, 1).to_owned(), code.strip_prefix('\n').unwrap_or(&code).to_owned())
        })
        .collect()
}

fn decode_entities(text: &str) -> String {
    re!(r"&(#\d+|[a-z]+);").replace_all_with(text, |c| {
        let known = match group(c, 1) {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            code => code.strip_prefix('#').and_then(|n| n.parse().ok()).and_then(char::from_u32),
        };
        known.map_or_else(|| group(c, 0).to_owned(), String::from)
    })
}

/// Drops the remaining tags. A loop, as `<[^>]*>` backtracks quadratically on unclosed "<".
fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(open) = rest.find('<') {
        let Some(length) = rest[open..].find('>') else { break };
        out.push_str(&rest[..open]);
        rest = &rest[open + length + 1..];
    }
    out + rest
}

/// Turns a pre-2019 page template into markdown in the layout of the later docs ("###" title, "####"
/// sections). `{{ name }}` code blocks come from the component's getters; the JavaScript copy of each
/// sample (shown by the TS/JS switch) is dropped.
fn html_to_markdown(html: &str, snippets: &HashMap<String, String>) -> String {
    // Code blocks are set aside, marked by a private-use character, so the tag stripping below
    // leaves them alone.
    let mut blocks: Vec<String> = Vec::new();
    let text = re!(r"<pre([^>]*)>\s*<code([^>]*)>([\s\S]*?)<\/code>\s*<\/pre>").replace_all_with(html, |c| {
        if re!(r"!\s*\w+\.isJsActive").test(group(c, 1)) {
            return String::new();
        }
        let language = re!(r"language-(\w+)").exec(group(c, 2)).map_or("", |l| group(&l, 1));
        let code = re!(r"\{\{\s*(\w+)\s*\}\}").replace_all_with(group(c, 3), |reference| {
            snippets.get(group(reference, 1)).map_or(group(reference, 0), String::as_str).to_owned()
        });
        blocks.push(format!("```{language}\n{}\n```", trim(&decode_entities(&code))));
        format!("\n\n\u{E000}{}\u{E000}\n\n", blocks.len() - 1)
    });
    let text =
        re!(r"\{\{\s*'([^']+)'\s*\|\s*extension[^}]*\}\}").replace_all_with(&text, |c| format!("{}.ts", group(c, 1)));
    let text = re!(r"<(h[3-5])[^>]*>([\s\S]*?)<\/\1>").replace_all_with(&text, |c| {
        let hashes = match group(c, 1) {
            "h3" => "###",
            "h4" => "####",
            _ => "#####",
        };
        format!("\n\n{hashes} {}\n\n", trim(group(c, 2)))
    });
    let text = re!(r"<code[^>]*>([\s\S]*?)<\/code>").replace_all_with(&text, |c| format!("`{}`", group(c, 1)));
    let text = re!(r"<\/?(?:strong|b)>").replace_all_with(&text, |_| "**".to_owned());
    let text = re!(r"<\/?(?:em|i)>").replace_all_with(&text, |_| "*".to_owned());
    let text = re!(r"<li\b[^>]*>").replace_all_with(&text, |_| "\n- ".to_owned());
    let text = re!(r"<\/t[dh]>\s*<t[dh]\b[^>]*>").replace_all_with(&text, |_| " | ".to_owned());
    let text =
        re!(r"<\/?(?:p|blockquote|ul|ol|table|tr|div|figure|li)\b[^>]*>").replace_all_with(&text, |_| "\n".to_owned());
    let text = re!(r"<br\s*\/?>").replace_all_with(&text, |_| "\n".to_owned());

    let text = decode_entities(&strip_tags(&text));
    let lines: Vec<&str> = text.split('\n').map(trim).collect();
    let text = re!(r"\n{3,}").replace_all_with(&lines.join("\n"), |_| "\n\n".to_owned());
    let text = re!("\u{E000}(\\d+)\u{E000}").replace_all_with(&text, |c| {
        group(c, 1).parse::<usize>().ok().and_then(|i| blocks.get(i)).cloned().unwrap_or_default()
    });
    trim(&text).to_owned()
}

/// The docs.nestjs.com route of a page, where it differs from the file name.
fn renamed(route: &str) -> &str {
    match route {
        "introduction" => "",
        "components" => "providers",
        "middlewares" => "middleware",
        "migration" => "migration-guide",
        "application-context" => "standalone-applications",
        route => route,
    }
}

/// "microservices/basics/basics.component.html" under HTML_PAGES -> "microservices/basics".
fn html_page_route(source_path: &str) -> String {
    let page = source_path.strip_prefix(HTML_PAGES).and_then(|p| p.strip_prefix('/')).unwrap_or(source_path);
    renamed(&re!(r"\/[^/]+\.component\.html$").remove_all(page)).to_owned()
}

/// Pages start with "### Title" and use "####" for sections: promote the first heading to the page
/// title. Code samples carry `@@filename(x)` markers and a JavaScript copy after `@@switch`: keep the
/// file name as a comment and only the TypeScript version.
fn clean_markdown(markdown: &str) -> String {
    let mut titled = false;
    let mut in_fence = false;
    let mut skipping = false;
    let mut out: Vec<String> = Vec::new();
    for line in markdown.split('\n') {
        if re!(r"^\s*```").test(line) {
            in_fence = !in_fence;
            skipping = false;
            out.push(line.to_owned());
        } else if in_fence {
            if trim(line) == "@@switch" {
                skipping = true;
            } else if !skipping {
                out.push(filename_comment(line).unwrap_or_else(|| line.to_owned()));
            }
        } else if !titled && re!(r"^#{1,6}\s").test(line) {
            titled = true;
            out.push(format!("#{}", line.trim_start_matches('#')));
        } else {
            out.push(line.to_owned());
        }
    }
    out.join("\n")
}

/// "  @@filename(cats.controller)" -> "  // cats.controller"
fn filename_comment(line: &str) -> Option<String> {
    let (indent, marker) = line.split_once("@@filename(")?;
    let name = trim_end(marker).strip_suffix(')')?;
    trim(indent).is_empty().then(|| format!("{indent}// {name}"))
}

/// NestJS docs: master snapshots for 4–9, one branch per past major ("10.0.0", "11.0.0") and master
/// for the current one. docs.nestjs.com only serves the current docs (/v10/... redirects there), so
/// past majors are cited on GitHub. When a new major ships, re-ingest NestJS so the previous one
/// moves to its branch's GitHub links.
pub fn versions(cache_dir: &Path) -> anyhow::Result<Vec<VersionSource>> {
    let releases = latest_per_major(&list_release_tags("nestjs/nest", "")?, |_| true);
    let latest = releases.last().map_or(0, |t| t.major);
    let mut past: Vec<(u32, String)> = list_branches(DOCS_REPO)?
        .into_iter()
        .filter_map(|branch| Some((branch.strip_suffix(".0.0")?.parse().ok()?, branch)))
        .filter(|(major, _)| (1..latest).contains(major))
        .collect();
    past.sort();
    let history = history_clone(cache_dir, DOCS_REPO, "master")?;
    let branch_majors: Vec<u32> = past.iter().map(|(major, _)| *major).collect();
    let mut versions = snapshot_versions(&|before| commit_before(&history, "master", before), &branch_majors)?;
    versions.extend(
        past.iter()
            .map(|(major, branch)| VersionSource::new(major, DOCS_REPO, branch, &["content"], github_source(branch))),
    );
    versions.push(VersionSource::new(latest, DOCS_REPO, "master", &["content"], "https://docs.nestjs.com/"));
    Ok(versions)
}

pub fn load_pages(checkout_dir: &Path, source: &VersionSource) -> anyhow::Result<Vec<SourcePage>> {
    let on_github = source.cited_on_github();
    let slugify =
        |heading: &str, _: &str, _: &[String]| if on_github { github_slug(heading) } else { kebab_slug(heading) };
    let from_html = |html: String, path: &str| {
        let component = checkout_dir.join(without(path, "", ".html").to_owned() + ".ts");
        // A page without its component keeps its text: only code samples come from there.
        let snippets = read(&component).map(|ts| component_snippets(&ts)).unwrap_or_default();
        Some(clean_markdown(&html_to_markdown(&html, &snippets)))
    };
    let repo = if source.paths.iter().any(|p| p == HTML_PAGES) {
        MarkdownRepo {
            split_depth: 4,
            slugify: &slugify,
            extensions: &[".component.html"],
            preprocess: &from_html,
            to_url_path: &|path, _| Some(html_page_route(path)),
        }
    } else {
        MarkdownRepo {
            split_depth: 4,
            slugify: &slugify,
            preprocess: &|markdown, _| Some(clean_markdown(&markdown)),
            to_url_path: &|path, _| {
                (!path.starts_with("content/discover/")).then(|| renamed(without(path, "content/", ".md")).to_owned())
            },
            ..Default::default()
        }
    };
    load_markdown_pages(checkout_dir, source, &repo)
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, time::Instant};

    use super::{super::testing::*, *};

    #[test]
    fn snapshots_master_just_before_each_next_major_shipped() {
        let versions = snapshot_versions(&dated, &[10, 11]).unwrap();
        assert_eq!(
            labels(&versions),
            [
                "4@sha-2018-05-13",
                "5@sha-2019-03-16",
                "6@sha-2020-03-13",
                "7@sha-2021-07-07",
                "8@sha-2022-07-08",
                "9@sha-2023-06-15"
            ]
        );
        // Nest 4 docs were Angular page templates, before markdown.
        assert_eq!(versions[0].paths, [HTML_PAGES]);
        assert_eq!(versions[1].paths, ["content"]);
        // The source file is linked, the URL path stays the docs.nestjs.com route.
        assert_eq!(versions[2].docs_base_url, "https://github.com/nestjs/docs.nestjs.com/blob/sha-2020-03-13/{source}");
    }

    #[test]
    fn majors_with_their_own_docs_branch_are_not_even_looked_up() {
        let asked = RefCell::new(Vec::new());
        let commit_at = |before: &str| {
            asked.borrow_mut().push(before.to_owned());
            dated(before)
        };
        let versions = snapshot_versions(&commit_at, &[9, 10, 11]).unwrap();
        assert_eq!(versions.iter().map(|v| &*v.version).collect::<Vec<_>>(), ["4", "5", "6", "7", "8"]);
        assert_eq!(asked.borrow().len(), 5);
        assert!(!asked.borrow().contains(&"2023-06-15".to_owned()));
    }

    #[test]
    fn promotes_the_first_heading_and_keeps_only_the_typescript_sample() {
        let markdown = "### Controllers\n\n#### Routing\n```typescript\n@@filename(cats.controller)\nexport class CatsController {}\n\
                        @@switch\nexport class CatsController { /* js */ }\n```";
        assert_eq!(
            clean_markdown(markdown),
            "# Controllers\n\n#### Routing\n```typescript\n// cats.controller\nexport class CatsController {}\n```"
        );
    }

    const COMPONENT_TS: &str = r"import { Component } from '@angular/core';
export class InterceptorsComponent extends BasePageComponent {
  get loggingInterceptor() {
    return `
export class LoggingInterceptor {
  log() { console.log(\`After \${Date.now()}ms\`); }
}`;
  }

  get loggingInterceptorJs() {
    return `
export class LoggingInterceptor { /* js */ }`;
  }
}";
    const LOGGING: &str = "export class LoggingInterceptor {\n  log() { console.log(`After ${Date.now()}ms`); }\n}";

    const PAGE_HTML: &str = r#"<div class="content">
  <h3>Interceptors</h3>
  <p>An interceptor implements the <code>NestInterceptor</code> interface &amp; is <strong>injectable</strong>.</p>
  <figure><img src="/assets/Interceptors_1.png" /></figure>
  <h4>Basics</h4>
  <ul>
    <li>bind <strong>extra logic</strong></li>
    <li>transform the <a routerLink="/guards">result</a></li>
  </ul>
  <span class="filename">{{ 'logging.interceptor' | extension: loggingT.isJsActive }}<app-tabs #loggingT></app-tabs></span>
  <pre [class.hide]="loggingT.isJsActive"><code class="language-typescript">{{ loggingInterceptor }}</code></pre>
  <pre [class.hide]="!loggingT.isJsActive"><code class="language-typescript">{{ loggingInterceptorJs }}</code></pre>
  <table><tr><td><code>@Get()</code></td><td>GET &lt;route&gt;</td></tr></table>
  <blockquote class="info"><strong>Hint</strong> Use them sparingly.</blockquote>
</div>"#;

    #[test]
    fn reads_the_getters_unescaping_the_template_literal() {
        let snippets = component_snippets(COMPONENT_TS);
        assert_eq!(snippets.len(), 2);
        assert_eq!(snippets["loggingInterceptor"], LOGGING);
    }

    #[test]
    fn turns_page_templates_into_markdown() {
        let markdown = html_to_markdown(PAGE_HTML, &component_snippets(COMPONENT_TS));
        for expected in [
            "### Interceptors",
            "#### Basics",
            "An interceptor implements the `NestInterceptor` interface & is **injectable**.",
            "- bind **extra logic**",
            "- transform the result",
            "`@Get()` | GET <route>",
            "**Hint** Use them sparingly.",
            "logging.interceptor.ts",
            &format!("```typescript\n{LOGGING}\n```"),
        ] {
            assert!(markdown.contains(expected), "missing {expected:?} in {markdown}");
        }
        assert!(!markdown.contains("/* js */"));
        assert!(
            !re!(r"<\/?(?:div|p|h\d|code|strong|ul|li|a|span|pre|table|tr|td|blockquote|figure|img)\b").test(&markdown)
        );
    }

    #[test]
    fn keeps_unknown_snippet_references_as_they_are() {
        let markdown = html_to_markdown("<pre><code>{{ missing }}</code></pre>", &HashMap::new());
        assert_eq!(markdown, "```\n{{ missing }}\n```");
    }

    #[test]
    fn reads_nest_4_page_components_under_their_later_routes() {
        let nest4 = snapshot_versions(&dated, &[]).unwrap().remove(0);
        let providers = "<h3>Providers</h3><p>Almost everything is a provider: services, repositories, factories and helpers can be injected.</p>";
        let page = |name: &str| format!("{HTML_PAGES}/{name}/{name}.component");
        let dir = checkout(&[
            (&format!("{}.html", page("interceptors")), PAGE_HTML),
            (&format!("{}.ts", page("interceptors")), COMPONENT_TS),
            (&format!("{}.html", page("components")), providers),
        ]);
        let pages = load_pages(dir.path(), &nest4).unwrap();
        assert_eq!(url_paths(&pages), ["providers", "interceptors"]);
        assert_eq!(pages[1].source_path, format!("{HTML_PAGES}/interceptors/interceptors.component.html"));
        assert!(outline(&pages[1]).contains(&("Interceptors", "Basics", Some("basics"))));
    }

    #[test]
    fn majors_cited_on_github_use_the_same_routes_as_the_current_one() {
        let dir = checkout(&[
            (
                "content/interceptors.md",
                "### Interceptors\n\n#### Basics\n\nEach interceptor implements the intercept() method, which takes the execution context and a call handler.",
            ),
            (
                "content/components.md",
                "### Providers\n\nProviders are a fundamental concept in Nest: many of the basic Nest classes may be treated as providers.",
            ),
            (
                "content/discover/who-uses.md",
                "### Who is using Nest?\n\nMany companies use Nest in production, from small startups to large enterprises worldwide.",
            ),
        ]);
        for base in ["https://github.com/x/blob/11.0.0/{source}", "https://docs.nestjs.com/"] {
            let source = VersionSource::new(11, DOCS_REPO, "11.0.0", &["content"], base);
            assert_eq!(url_paths(&load_pages(dir.path(), &source).unwrap()), ["providers", "interceptors"]);
        }
    }

    #[test]
    fn strips_complete_tags_only() {
        for (html, text) in [
            ("<p class=\"x\">Text <b>bold</b></p>", "Text bold"),
            ("a < b and c", "a < b and c"),
            ("open <tag without end", "open <tag without end"),
            ("<<a>b>", "b>"),
            ("", ""),
        ] {
            assert_eq!(strip_tags(html), text);
        }
        let started = Instant::now();
        strip_tags(&"<".repeat(200_000));
        assert!(started.elapsed().as_millis() < 200);
    }
}
