use std::path::Path;

use semver_sage_core::{js::JsRegex, re};

use super::{
    SourcePage, VersionSource,
    markdown_repo::{MarkdownRepo, frontmatter_field, github_blob_base, load_markdown_pages, without},
    snapshots::{CommitAt, snapshot_sources},
};
use crate::{
    chunker::github_slug,
    git::{ReleaseTag, commit_before, history_clone, latest_per_minor, list_release_tags},
};

const REPO: &str = "reactjs/react.dev";
const LEGACY_REPO: &str = "facebook/react";

/// React keeps each major's docs on a branch of reactjs/react.dev: `v17.0.2` (the Gatsby-era
/// reactjs.org, class components first), `v18` and `main` (react.dev, hooks first).
fn branch_versions() -> [VersionSource; 3] {
    let react_dev = ["src/content/learn", "src/content/reference"];
    [
        VersionSource::new(17, REPO, "v17.0.2", &["content/docs"], "https://17.reactjs.org/"),
        VersionSource::new(18, REPO, "v18", &react_dev, "https://18.react.dev/"),
        VersionSource::new(19, REPO, "main", &react_dev, "https://react.dev/"),
    ]
}

/// npm publish dates of 16.1.0 … 16.14.0 and 17.0.0 (`npm view react time`): React 16.N ends at index N.
const RELEASES_AFTER_16_MINORS: [&str; 15] = [
    "2017-11-09",
    "2017-11-28",
    "2018-03-29",
    "2018-05-24",
    "2018-09-06",
    "2018-10-23",
    "2018-12-20",
    "2019-02-06",
    "2019-08-08",
    "2019-09-27",
    "2019-10-22",
    "2019-11-14",
    "2020-02-26",
    "2020-10-14",
    "2020-10-20",
];

/// React 16.0–16.14: reactjs.org (react.dev's history, same layout and URLs as 17) as it stood just
/// before the next release, so each minor gets the docs written for it. Cited on 16.reactjs.org.
fn react16_versions(commit_at: CommitAt) -> anyhow::Result<Vec<VersionSource>> {
    let snapshots = RELEASES_AFTER_16_MINORS.iter().enumerate().map(|(minor, before)| (format!("16.{minor}"), *before));
    snapshot_sources(snapshots, commit_at, |version, sha| {
        VersionSource::new(version, REPO, sha, &["content/docs"], "https://16.reactjs.org/")
    })
}

/// React 0.3–15.6: the Jekyll docs in facebook/react `docs/` at each minor's last release, cited on
/// GitHub (no hosted site left).
fn legacy_versions(tags: &[ReleaseTag]) -> Vec<VersionSource> {
    // Security releases cut from old branches in October 2020, after the docs had left the repo.
    let has_docs =
        |t: &ReleaseTag| matches!(t.major, 0 | 15) && !matches!((t.major, t.minor, t.patch), (0, 14, 10) | (15, 7, 0));
    latest_per_minor(tags, has_docs)
        .iter()
        .map(|t| {
            let version = format!("{}.{}", t.major, t.minor);
            let paths = ["docs/docs", "docs/tips", "docs/tutorial"];
            VersionSource::new(version, LEGACY_REPO, &t.tag, &paths, github_blob_base(LEGACY_REPO, &t.tag))
        })
        .collect()
}

/// Legacy pages are cited by their file path; translations ("02-displaying-data.zh-CN.md") are skipped.
fn legacy_url_path(source_path: &str) -> Option<String> {
    (!re!(r"\.[a-z]{2}-[A-Z]{2}\.md$").test(source_path)).then(|| source_path.to_owned())
}

/// react.dev: "src/content/reference/react/useState.md" -> "reference/react/useState"
fn react_dev_url_path(source_path: &str) -> String {
    without(without(source_path, "src/content/", ".md"), "", "/index").to_owned()
}

pub fn versions(cache_dir: &Path) -> anyhow::Result<Vec<VersionSource>> {
    let history = history_clone(cache_dir, REPO, "main")?;
    let mut versions = legacy_versions(&list_release_tags(LEGACY_REPO, "")?);
    versions.extend(react16_versions(&|before| commit_before(&history, "main", before))?);
    versions.extend(branch_versions());
    Ok(versions)
}

pub fn load_pages(checkout_dir: &Path, source: &VersionSource) -> anyhow::Result<Vec<SourcePage>> {
    let repo = if source.repo == LEGACY_REPO {
        MarkdownRepo {
            slugify: &|heading, _, _| github_slug(heading),
            to_url_path: &|path, _| legacy_url_path(path),
            ..Default::default()
        }
    } else {
        MarkdownRepo {
            to_url_path: &|path, markdown| {
                // reactjs.org pages declare their URL ("permalink: docs/react-api.html").
                if path.starts_with("content/docs/") {
                    frontmatter_field(markdown, "permalink")
                } else {
                    Some(react_dev_url_path(path))
                }
            },
            ..Default::default()
        }
    };
    load_markdown_pages(checkout_dir, source, &repo)
}

#[cfg(test)]
mod tests {
    use anyhow::bail;

    use super::{super::testing::*, *};
    use crate::git::release;

    #[test]
    fn indexes_the_last_release_of_each_legacy_minor_that_has_docs() {
        // 0.14.10 (tagged without "v") and 15.7.0 are the 2020 releases without docs; 16+ is on reactjs.org.
        let mut tags =
            ["0.3.3", "0.14.2", "0.14.8", "15.6.1", "15.6.2", "15.7.0", "16.0.0", "17.0.2"].map(release).to_vec();
        tags.push(ReleaseTag { tag: "0.14.10".into(), ..release("0.14.10") });
        let versions = legacy_versions(&tags);
        assert_eq!(labels(&versions), ["0.3@v0.3.3", "0.14@v0.14.8", "15.6@v15.6.2"]);
        assert_eq!(versions[2].docs_base_url, "https://github.com/facebook/react/blob/v15.6.2/");
        assert_eq!(versions[2].paths, ["docs/docs", "docs/tips", "docs/tutorial"]);
    }

    #[test]
    fn snapshots_each_16_minor_before_the_next_release() {
        let versions = react16_versions(&dated).unwrap();
        assert_eq!(versions.len(), 15);
        assert_eq!(labels(&versions)[0], "16.0@sha-2017-11-09");
        // 16.8 (hooks, released 2019-02-06) is the site as it stood when 16.9 shipped.
        assert_eq!(labels(&versions)[8], "16.8@sha-2019-08-08");
        assert_eq!(labels(&versions)[14], "16.14@sha-2020-10-20");
        assert_eq!(versions[8].docs_base_url, "https://16.reactjs.org/");
    }

    #[test]
    fn a_failed_snapshot_lookup_stops_instead_of_indexing_a_wrong_commit() {
        let error = react16_versions(&|before| bail!("No commit on main before {before}")).unwrap_err();
        assert_eq!(error.to_string(), "No commit on main before 2017-11-09");
    }

    #[test]
    fn maps_files_to_routes_and_skips_translations() {
        assert_eq!(
            legacy_url_path("docs/docs/02-displaying-data.md").as_deref(),
            Some("docs/docs/02-displaying-data.md")
        );
        assert_eq!(legacy_url_path("docs/docs/02-displaying-data.zh-CN.md"), None);
        assert_eq!(legacy_url_path("docs/docs/10-addons.ko-KR.md"), None);
        assert_eq!(react_dev_url_path("src/content/reference/react/useState.md"), "reference/react/useState");
        assert_eq!(react_dev_url_path("src/content/learn/index.md"), "learn");
    }

    #[test]
    fn loads_legacy_docs_with_github_anchors() {
        let body = "## Getting Started\n\nThe most basic thing you can do with a UI is display some data, and React keeps it in sync.";
        let dir = checkout(&[
            (
                "docs/docs/02-displaying-data.md",
                &format!(
                    "---\nid: displaying-data\ntitle: Displaying Data\npermalink: displaying-data.html\n---\n\n{body}"
                ),
            ),
            ("docs/docs/02-displaying-data.zh-CN.md", &format!("---\ntitle: 显示数据\n---\n\n{body}")),
            (
                "docs/tips/03-if-else-in-JSX.md",
                "---\ntitle: If-Else in JSX\n---\n\n`if-else` statements do not work inside JSX because JSX is just syntactic sugar for function calls.",
            ),
        ]);
        let pages = load_pages(dir.path(), &legacy_versions(&[release("0.14.8")])[0]).unwrap();
        assert_eq!(url_paths(&pages), ["docs/docs/02-displaying-data.md", "docs/tips/03-if-else-in-JSX.md"]);
        assert_eq!(outline(&pages[0]), [("Displaying Data", "Getting Started", Some("getting-started"))]);
    }

    #[test]
    fn loads_reactjs_org_docs_by_permalink_and_skips_pages_without_one() {
        let dir = checkout(&[
            (
                "content/docs/hooks-intro.md",
                "---\ntitle: Introducing Hooks\npermalink: docs/hooks-intro.html\n---\n\n## Video Introduction\n\n*Hooks* are a new addition in React 16.8. They let you use state without writing a class.",
            ),
            (
                "content/docs/nav.md",
                "---\ntitle: Nav\n---\n\nNavigation data that is not a published page of the docs site at all.",
            ),
        ]);
        let pages = load_pages(dir.path(), &react16_versions(&dated).unwrap()[8]).unwrap();
        assert_eq!(url_paths(&pages), ["docs/hooks-intro.html"]);
        assert_eq!(outline(&pages[0]), [("Introducing Hooks", "Video Introduction", Some("video-introduction"))]);
    }
}
