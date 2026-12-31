use std::path::Path;

use semver_sage_core::{
    js::{JsRegex, group},
    re,
    retriever::SOURCE_PLACEHOLDER,
};

use super::{
    SourcePage, VersionSource,
    markdown_repo::{MarkdownRepo, github_blob_base, load_markdown_pages, strip_order_prefixes, without},
    snapshots::{CommitAt, snapshot_sources},
};
use crate::{
    chunker::{capitalize, github_slug},
    git::{commit_before, history_clone, latest_per_major, list_release_tags},
};

const REPO: &str = "nuxt/nuxt";
const MIN_MAJOR: u32 = 3;
/// Nuxt 1 docs: nuxt/docs (archived) just before Nuxt 2.0.0 shipped, cited on GitHub.
const NUXT1_REPO: &str = "nuxt/docs";
const NUXT1_BEFORE: &str = "2018-09-21";
const NUXT2_DOCS: &str = "content/en/docs/";
const CALLOUTS: [&str; 6] = ["note", "tip", "warning", "important", "caution", "alert"];

/// Nuxt 1 at a nuxt/docs commit: English guide, API and FAQ pages, under their nuxtjs.org routes.
fn nuxt1_version(commit_at: CommitAt) -> anyhow::Result<Vec<VersionSource>> {
    snapshot_sources([("1", NUXT1_BEFORE)], commit_at, |version, sha| {
        let base = github_blob_base(NUXT1_REPO, sha) + SOURCE_PLACEHOLDER;
        VersionSource::new(version, NUXT1_REPO, sha, &["en/guide", "en/api", "en/faq"], base)
    })
}

/// Nuxt docs use MDC components: `::note ... ::` blocks become a bold label plus their text;
/// inline components on their own line (`:read-more{to="..."}`, `:link-example{...}`) are dropped.
fn clean_mdc(markdown: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut in_fence = false;
    for line in markdown.split('\n') {
        if re!(r"^\s*(```|~~~)").test(line) {
            in_fence = !in_fence;
        }
        if in_fence {
            out.push(line.to_owned());
        } else if let Some(block) = re!(r"^\s*::+([\w-]+)?(\{.*\})?\s*$").exec(line) {
            let name = group(&block, 1);
            if CALLOUTS.contains(&name) {
                out.push(format!("**{}**", capitalize(name)));
            }
        } else if !re!(r"^\s*:[\w-]+\{.*\}\s*$").test(line) {
            out.push(line.to_owned());
        }
    }
    out.join("\n")
}

/// Nuxt 1 docs come from a nuxt/docs snapshot, Nuxt 2 from nuxt/website-v2 (v2.nuxt.com), Nuxt 3+
/// from nuxt/nuxt `docs/` at the newest release of each major, cited on nuxt.com/docs/<major>.x/.
pub fn versions(cache_dir: &Path) -> anyhow::Result<Vec<VersionSource>> {
    let tags = latest_per_major(&list_release_tags(REPO, "")?, |t| t.major >= MIN_MAJOR);
    let history = history_clone(cache_dir, NUXT1_REPO, "master")?;
    let mut versions = nuxt1_version(&|before| commit_before(&history, "master", before))?;
    versions.push(VersionSource::new(2, "nuxt/website-v2", "main", &["content/en/docs"], "https://v2.nuxt.com/"));
    versions.extend(tags.iter().map(|t| {
        VersionSource::new(t.major, REPO, &t.tag, &["docs"], format!("https://nuxt.com/docs/{}.x/", t.major))
    }));
    Ok(versions)
}

pub fn load_pages(checkout_dir: &Path, source: &VersionSource) -> anyhow::Result<Vec<SourcePage>> {
    let repo = if source.repo == NUXT1_REPO {
        MarkdownRepo {
            slugify: &|heading, _, _| github_slug(heading),
            // "en/guide/routing.md" -> "guide/routing", "en/guide/index.md" -> "guide"
            to_url_path: &|path, _| Some(without(without(path, "en/", ".md"), "", "/index").to_owned()),
            ..Default::default()
        }
    } else {
        MarkdownRepo {
            preprocess: &|markdown, _| Some(clean_mdc(&markdown)),
            to_url_path: &|path, _| {
                if re!(r"(^|\/)(\d+\.)?community\/").test(path) {
                    return None;
                }
                Some(match path.strip_prefix(NUXT2_DOCS) {
                    // v2: "content/en/docs/3.features/4.data-fetching.md" -> "docs/features/data-fetching"
                    Some(page) => format!("docs/{}", strip_order_prefixes(page)),
                    // v3+: "docs/4.api/2.composables/use-fetch.md" -> "api/composables/use-fetch"
                    None => strip_order_prefixes(path.strip_prefix("docs/").unwrap_or(path)),
                })
            },
            ..Default::default()
        }
    };
    load_markdown_pages(checkout_dir, source, &repo)
}

#[cfg(test)]
mod tests {
    use super::{super::testing::*, *};

    #[test]
    fn turns_callouts_into_labels_and_drops_inline_components() {
        let markdown = "::note\nCall it in setup.\n::\n:read-more{to=\"/docs/guide\"}\n::tip{to=\"/docs/x\"}\nUse createUseFetch.\n::\n\
                        ```ts\n::not-mdc-inside-code\n```";
        assert_eq!(
            clean_mdc(markdown),
            "**Note**\nCall it in setup.\n**Tip**\nUse createUseFetch.\n```ts\n::not-mdc-inside-code\n```"
        );
    }

    #[test]
    fn snapshots_nuxt_1_just_before_nuxt_2_shipped() {
        let base = "https://github.com/nuxt/docs/blob/sha-2018-09-21/{source}";
        assert_eq!(
            nuxt1_version(&dated).unwrap(),
            [VersionSource::new(1, "nuxt/docs", "sha-2018-09-21", &["en/guide", "en/api", "en/faq"], base)]
        );
    }

    #[test]
    fn maps_nuxt_1_pages_to_their_routes_titled_from_the_frontmatter() {
        let body = "Nuxt.js automatically generates the vue-router configuration based on your file tree.";
        let dir = checkout(&[
            ("en/guide/routing.md", &format!("---\ntitle: Routing\n---\n\n## Basic Routes\n\n{body}")),
            ("en/guide/index.md", &format!("---\ntitle: Introduction\n---\n\n## What is Nuxt.js?\n\n{body}")),
        ]);
        let pages = load_pages(dir.path(), &nuxt1_version(&dated).unwrap()[0]).unwrap();
        assert_eq!(url_paths(&pages), ["guide", "guide/routing"]);
        assert_eq!(outline(&pages[1]), [("Routing", "Basic Routes", Some("basic-routes"))]);
    }

    #[test]
    fn later_routes_drop_order_prefixes_and_community_pages() {
        let page = "# T\n\nEnough text to be kept as a chunk of its own by the chunker, really: the shortest ones are dropped.";
        let dir = checkout(&[
            ("docs/4.api/2.composables/use-fetch.md", page),
            ("docs/5.community/1.help.md", page),
            ("content/en/docs/3.features/4.data-fetching.md", page),
        ]);
        let load = |path| load_pages(dir.path(), &VersionSource::new(3, REPO, "x", &[path], "")).unwrap();
        assert_eq!(url_paths(&load("docs")), ["api/composables/use-fetch"]);
        assert_eq!(url_paths(&load("content/en/docs")), ["docs/features/data-fetching"]);
    }
}
