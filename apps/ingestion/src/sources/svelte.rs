use std::path::Path;

use semver_sage_core::{
    js::{JsRegex, collapse_spaces, trim},
    re,
};

use super::{
    SourcePage, VersionSource,
    markdown_repo::{MarkdownRepo, file_name, github_blob_base, load_markdown_pages, strip_order_prefixes},
    snapshots::{CommitAt, snapshot_sources},
};
use crate::{
    chunker::github_slug,
    git::{commit_before, history_clone, latest_per_major, list_release_tags},
};

const REPO: &str = "sveltejs/svelte";
const SITE_REPO: &str = "sveltejs/v2.svelte.dev";
const MIN_MAJOR: u32 = 3;

/// Svelte 1 and 2: the guide of the old svelte.technology site (sveltejs/v2.svelte.dev, archived),
/// cited on GitHub since v2.svelte.dev is down. 2 is the repo's head; 1 is the site as it stood
/// when 2.0.0 shipped (npm, 2018-04-19).
fn site_versions(commit_at: CommitAt) -> anyhow::Result<Vec<VersionSource>> {
    let site = |version: &str, reference: &str| {
        VersionSource::new(version, SITE_REPO, reference, &["content/guide"], github_blob_base(SITE_REPO, reference))
    };
    let mut versions = snapshot_sources([("1", "2018-04-19")], commit_at, site)?;
    versions.push(site("2", "master"));
    Ok(versions)
}

/// svelte.dev (5+): case kept, "$" and "." kept: "Deep state" -> "Deep-state", "$state.raw".
fn svelte5_slug(heading: &str) -> String {
    let kept = re!(r"[^\p{L}\p{N}$._\s-]").remove_all(heading);
    collapse_spaces(trim(&kept)).replace(' ', "-")
}

/// v4.svelte.dev: lowercase, h3+ prefixed with the parent h2: "script-1-export-creates-a-component-prop".
fn svelte4_slug(heading: &str, parents: &[String]) -> String {
    let slug = |text: &str| {
        let kept = re!(r"[^\p{L}\p{N}$\s-]").replace_all_with(&text.to_lowercase(), |_| " ".to_owned());
        re!(r"[\s-]+").replace_all_with(trim(&kept), |_| "-".to_owned())
    };
    parents.first().map(String::as_str).into_iter().chain([heading]).map(slug).collect::<Vec<_>>().join("-")
}

/// Svelte docs from sveltejs/svelte at the newest release of each major: 3 (site/content/docs, no
/// hosted site left: cited on GitHub), 4 (v4.svelte.dev) and 5+ (svelte.dev/docs/svelte).
pub fn versions(cache_dir: &Path) -> anyhow::Result<Vec<VersionSource>> {
    let history = history_clone(cache_dir, SITE_REPO, "master")?;
    let mut versions = site_versions(&|before| commit_before(&history, "master", before))?;
    // Releases are tagged "v3.59.2" up to 3.x and "svelte@5.57.2" since.
    let tags = [list_release_tags(REPO, "")?, list_release_tags(REPO, "svelte@")?].concat();
    let tags = latest_per_major(&tags, |t| t.major >= MIN_MAJOR);
    let latest = tags.last().map_or(0, |t| t.major);
    versions.extend(tags.iter().map(|t| {
        let path = if t.major == 3 { "site/content/docs" } else { "documentation/docs" };
        let base = match t.major {
            3 => github_blob_base(REPO, &t.tag),
            4 => "https://v4.svelte.dev/docs/".to_owned(),
            major if major == latest => "https://svelte.dev/docs/svelte/".to_owned(),
            major => format!("https://v{major}.svelte.dev/docs/svelte/"),
        };
        VersionSource::new(t.major, REPO, &t.tag, &[path], base)
    }));
    Ok(versions)
}

pub fn load_pages(checkout_dir: &Path, source: &VersionSource) -> anyhow::Result<Vec<SourcePage>> {
    let major: u32 = source.version.parse()?;
    // 1–3 are cited on GitHub: file paths and GitHub anchors.
    let repo = MarkdownRepo {
        slugify: &|heading, _, parents| match major {
            ..=3 => github_slug(heading),
            4 => svelte4_slug(heading, parents),
            _ => svelte5_slug(heading),
        },
        to_url_path: &|path, _| match file_name(path) {
            _ if major <= 3 => Some(path.to_owned()),
            // Section index pages have no content of their own.
            "index.md" => None,
            // "documentation/docs/02-runes/02-$state.md" -> "$state"
            _ => Some(file_name(&strip_order_prefixes(path)).to_owned()),
        },
        ..Default::default()
    };
    load_markdown_pages(checkout_dir, source, &repo)
}

#[cfg(test)]
mod tests {
    use super::{super::testing::*, *};

    #[test]
    fn takes_1_from_the_site_history_and_2_from_the_archived_head_both_on_github() {
        let versions = site_versions(&dated).unwrap();
        assert_eq!(labels(&versions), ["1@sha-2018-04-19", "2@master"]);
        assert_eq!(versions[0].docs_base_url, "https://github.com/sveltejs/v2.svelte.dev/blob/sha-2018-04-19/");
        assert_eq!(versions[1].docs_base_url, "https://github.com/sveltejs/v2.svelte.dev/blob/master/");
    }

    #[test]
    fn anchors_match_svelte_dev() {
        assert_eq!(svelte5_slug("Deep state"), "Deep-state");
        assert_eq!(svelte5_slug("$state.raw"), "$state.raw");
    }

    #[test]
    fn anchors_match_v4_svelte_dev_with_their_section_in_front() {
        let script = ["<script>".to_owned()];
        assert_eq!(svelte4_slug("<script>", &[]), "script");
        assert_eq!(
            svelte4_slug("1. export creates a component prop", &script),
            "script-1-export-creates-a-component-prop"
        );
        assert_eq!(
            svelte4_slug("3. $: marks a statement as reactive", &script),
            "script-3-$-marks-a-statement-as-reactive"
        );
    }

    #[test]
    fn routes_are_the_page_name_from_4_on() {
        let page = "# T\n\nEnough text to be kept as a chunk of its own by the chunker, really: the shortest ones are dropped.";
        let dir = checkout(&[
            ("documentation/docs/02-runes/02-$state.md", page),
            ("documentation/docs/02-runes/index.md", page),
        ]);
        let load = |version| {
            load_pages(dir.path(), &VersionSource::new(version, REPO, "x", &["documentation/docs"], "")).unwrap()
        };
        assert_eq!(url_paths(&load(5)), ["$state"]);
        assert_eq!(url_paths(&load(3)).len(), 2);
    }
}
