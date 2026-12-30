use std::{collections::HashMap, path::Path};

use semver_sage_core::{
    js::{JsRegex, group, is_js_space, trim, trim_end},
    re,
};
use serde_json::Value;

use super::{
    SourcePage, VersionSource,
    markdown_repo::{MarkdownRepo, load_markdown_pages, read, without},
};
use crate::git::{ReleaseTag, latest_per_major, list_release_tags};

const REPO: &str = "angular/angular";
const MIN_MAJOR: u32 = 2;
/// The Angular 2 site's repo, at its last commit before Angular 4.0 shipped (2017-03-22).
const ANGULAR_IO_REPO: &str = "angular/angular.io";
const ANGULAR_IO_V2_COMMIT: &str = "8d307c53da0b711220af96e67bb74a0d9acb23b6";
const ANGULAR_IO_DOCS: &str = "public/docs/ts/latest/";
const ANGULAR_IO_FOLDERS: [&str; 3] = ["guide", "cookbook", "tutorial"];
/// angular.io (aio/) served the docs up to 17; angular.dev (adev/) from 18.
const LAST_AIO_MAJOR: u32 = 17;
const ADEV_CONTENT: &str = "adev/src/content/";
const ADEV_NAV: &str = "adev/src/app/sub-navigation-data.ts";

fn decode_entities(text: &str) -> String {
    text.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&amp;", "&")
}

fn language(attributes: &str) -> String {
    re!(r#"language="([\w-]+)""#).exec(attributes).map_or_else(String::new, |c| group(&c, 1).to_owned())
}

/// Inline <docs-code> / <code-example> blocks become fenced code; ones that only point at example
/// files (path="...") carry no text and are dropped. Old `{@a anchor}` markers go too.
fn clean_markdown(markdown: &str) -> String {
    let text = re!(r"\{@a [^}]*\}").remove_all(markdown);
    let text = re!(r"<(docs-code|code-example)(?=[\s/>])[^>]*\/>").remove_all(&text);
    re!(r"<(docs-code|code-example)(?=[\s>])([^>]*)>([\s\S]*?)<\/\1>").replace_all_with(&text, |c| {
        let body = group(c, 3);
        if trim(body).is_empty() {
            return String::new();
        }
        let code = decode_entities(trim_end(body.trim_start_matches('\n')));
        format!("\n```{}\n{code}\n```\n", language(group(c, 2)))
    })
}

/// angular.dev routes come from its navigation data: contentPath -> path.
fn adev_routes(nav_source: &str) -> HashMap<String, String> {
    re!(r"path:\s*'([^']+)',\s*contentPath:\s*'([^']+)'")
        .captures_iter(nav_source)
        .map_while(Result::ok)
        .map(|c| (group(&c, 2).to_owned(), group(&c, 1).to_owned()))
        .collect()
}

fn indent(line: &str) -> usize {
    line.chars().take_while(|c| is_js_space(*c)).count()
}

/// Angular 2's angular.io was its own repo of Jade templates, prose in `:marked` blocks and inline
/// `code-example(...)` blocks. Keep just those, as markdown, under the page title.
fn jade_to_markdown(jade: &str, title: Option<&str>) -> String {
    let jade = jade.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines = jade.split('\n').peekable();
    let mut out: Vec<String> = title.map(|t| vec![format!("# {t}"), String::new()]).unwrap_or_default();
    while let Some(line) = lines.next() {
        let code = re!(r"^\s*code-example\(([^)]*)\)\.?\s*$").exec(line);
        if code.is_none() && !re!(r"^\s*:marked\s*$").test(line) {
            continue;
        }
        let outer = indent(line);
        let mut block = Vec::new();
        while let Some(inner) = lines.next_if(|l| trim(l).is_empty() || indent(l) > outer) {
            block.push(inner);
        }
        let Some(content_indent) = block.iter().filter(|l| !trim(l).is_empty()).map(|l| indent(l)).min() else {
            continue;
        };
        let dedented: Vec<String> = block.iter().map(|l| l.chars().skip(content_indent).collect()).collect();
        let dedented = dedented.join("\n");
        let text = trim(&dedented);
        match code {
            Some(code) => {
                out.extend([format!("```{}", language(group(&code, 1))), decode_entities(text), "```".into()]);
            }
            None => out.push(text.to_owned()),
        }
        out.push(String::new());
    }
    out.join("\n")
}

/// Page titles of the Angular 2 site, from each folder's _data.json
/// ({ "architecture": { "title": ... } }), where it has one.
fn angular_io_titles(checkout_dir: &Path) -> HashMap<String, String> {
    let mut titles = HashMap::new();
    for folder in ANGULAR_IO_FOLDERS {
        let file = checkout_dir.join(ANGULAR_IO_DOCS).join(folder).join("_data.json");
        let data: Option<Value> = read(&file).ok().and_then(|json| serde_json::from_str(&json).ok());
        for (page, meta) in data.as_ref().and_then(Value::as_object).into_iter().flatten() {
            if let Some(title) = meta["title"].as_str().filter(|t| !t.is_empty()) {
                titles.insert(format!("{folder}/{page}"), title.to_owned());
            }
        }
    }
    titles
}

/// Angular guides at the newest release of each major since 2: Angular 2 from the old angular.io repo
/// (v2.angular.io), 4–17 from angular/angular aio/ (vNN.angular.io), 18+ from adev/
/// (vNN.angular.dev). There never was an Angular 3.
fn release_versions(tags: &[ReleaseTag]) -> Vec<VersionSource> {
    latest_per_major(tags, |t| t.major >= MIN_MAJOR)
        .iter()
        .map(|t| match t.major {
            2 => {
                let paths = ANGULAR_IO_FOLDERS.map(|folder| format!("{ANGULAR_IO_DOCS}{folder}"));
                let paths = paths.each_ref().map(String::as_str);
                VersionSource::new(
                    2,
                    ANGULAR_IO_REPO,
                    ANGULAR_IO_V2_COMMIT,
                    &paths,
                    "https://v2.angular.io/docs/ts/latest/",
                )
            }
            major if major <= LAST_AIO_MAJOR => {
                VersionSource::new(major, REPO, &t.tag, &["aio/content/guide"], format!("https://v{major}.angular.io/"))
            }
            major => {
                let paths = [
                    "adev/src/content/guide",
                    "adev/src/content/introduction",
                    "adev/src/content/best-practices",
                    "adev/src/content/tools",
                    "adev/src/content/ecosystem",
                    "adev/src/content/reference",
                    "adev/src/app",
                ];
                VersionSource::new(major, REPO, &t.tag, &paths, format!("https://v{major}.angular.dev/"))
            }
        })
        .collect()
}

pub fn versions() -> anyhow::Result<Vec<VersionSource>> {
    Ok(release_versions(&list_release_tags(REPO, "")?))
}

pub fn load_pages(checkout_dir: &Path, source: &VersionSource) -> anyhow::Result<Vec<SourcePage>> {
    if source.repo == ANGULAR_IO_REPO {
        let titles = angular_io_titles(checkout_dir);
        let page = |source_path: &str| without(source_path, ANGULAR_IO_DOCS, ".jade").to_owned();
        let repo = MarkdownRepo {
            extensions: &[".jade"],
            preprocess: &|jade, path| Some(jade_to_markdown(&jade, titles.get(&page(path)).map(String::as_str))),
            // "public/docs/ts/latest/guide/architecture.jade" -> "guide/architecture.html"; "_*" are partials
            to_url_path: &|path, _| (!re!(r"\/_[^/]*$").test(path)).then(|| format!("{}.html", page(path))),
            ..Default::default()
        };
        return load_markdown_pages(checkout_dir, source, &repo);
    }
    let routes = read(&checkout_dir.join(ADEV_NAV)).map(|nav| adev_routes(&nav)).unwrap_or_default();
    let repo = MarkdownRepo {
        preprocess: &|markdown, _| Some(clean_markdown(&markdown)),
        to_url_path: &|path, _| {
            // aio: "aio/content/guide/forms-overview.md" -> "guide/forms-overview"
            if path.starts_with("aio/content/") {
                return Some(without(path, "aio/content/", ".md").to_owned());
            }
            // adev: "adev/src/content/guide/signals/overview.md" -> route "guide/signals"
            let content_path = path.strip_prefix(ADEV_CONTENT)?;
            let content_path = without(content_path, "", ".md");
            let route = routes.get(content_path).map(String::as_str);
            Some(route.unwrap_or_else(|| without(content_path, "", "/overview")).to_owned())
        },
        ..Default::default()
    };
    load_markdown_pages(checkout_dir, source, &repo)
}

#[cfg(test)]
mod tests {
    use super::{super::testing::*, *};
    use crate::git::release;

    #[test]
    fn reads_each_era_of_the_docs_from_its_own_site() {
        let versions = release_versions(&["2.4.10", "4.4.7", "17.3.12", "18.2.0", "18.1.9"].map(release));
        assert_eq!(labels(&versions), [&format!("2@{ANGULAR_IO_V2_COMMIT}"), "4@v4.4.7", "17@v17.3.12", "18@v18.2.0"]);
        let bases: Vec<&str> = versions.iter().map(|v| v.docs_base_url.as_str()).collect();
        assert_eq!(
            bases,
            [
                "https://v2.angular.io/docs/ts/latest/",
                "https://v4.angular.io/",
                "https://v17.angular.io/",
                "https://v18.angular.dev/"
            ]
        );
    }

    #[test]
    fn turns_inline_code_tags_into_fences_and_decodes_entities() {
        let out =
            clean_markdown("<code-example language=\"html\">\n&lt;input [formControl]=\"name\"&gt;\n</code-example>");
        assert!(out.contains("```html\n<input [formControl]=\"name\">\n```"), "{out}");
    }

    #[test]
    fn drops_examples_that_only_reference_files_but_not_multi_file_wrappers() {
        let out = clean_markdown(
            "{@a setup}\n<code-example path=\"forms/src/app/app.component.ts\" region=\"x\"></code-example>\n\
             <docs-code-multifile path=\"a.ts\">\n<docs-code path=\"a.ts\" />\n</docs-code-multifile>\n\
             <docs-code language=\"ts\">\nconst count = signal(0);\n</docs-code>",
        );
        assert!(!out.contains("{@a") && !out.contains("region=\"x\""), "{out}");
        assert!(out.contains("<docs-code-multifile"), "{out}");
        assert!(out.contains("```ts\nconst count = signal(0);\n```"), "{out}");
    }

    #[test]
    fn maps_content_files_to_their_angular_dev_routes() {
        let nav = "{\n label: 'What is Angular?',\n path: 'overview',\n contentPath: 'introduction/what-is-angular',\n },\n\
                   { label: 'Overview', path: 'guide/signals', contentPath: 'guide/signals/overview' }";
        let routes = adev_routes(nav);
        assert_eq!(routes["introduction/what-is-angular"], "overview");
        assert_eq!(routes["guide/signals/overview"], "guide/signals");
    }

    #[test]
    fn keeps_marked_prose_and_inline_code_examples_under_the_page_title() {
        let jade = "block includes\n  include ../_util-fns\n\n:marked\n  ## Modules\n\n  Angular apps are modular.\nfigure\n  \
                    img(src=\"x.png\")\n+makeExample('app/app.module.ts')\ncode-example(language=\"sh\").\n  npm install";
        assert_eq!(
            jade_to_markdown(jade, Some("Architecture Overview")),
            "# Architecture Overview\n\n## Modules\n\nAngular apps are modular.\n\n```sh\nnpm install\n```\n"
        );
    }

    #[test]
    fn angular_2_pages_take_their_title_from_the_folder_data_and_skip_partials() {
        let jade = ":marked\n  Angular apps are modular and Angular has its own modularity system called NgModules.";
        let dir = checkout(&[
            ("public/docs/ts/latest/guide/architecture.jade", jade),
            ("public/docs/ts/latest/guide/_partial.jade", jade),
            ("public/docs/ts/latest/guide/_data.json", r#"{"architecture": {"title": "Architecture Overview"}}"#),
        ]);
        let source = release_versions(&[release("2.4.10")]).remove(0);
        let pages = load_pages(dir.path(), &source).unwrap();
        assert_eq!(url_paths(&pages), ["guide/architecture.html"]);
        assert_eq!(pages[0].chunks[0].page_title, "Architecture Overview");
    }
}
