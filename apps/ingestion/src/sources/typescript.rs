use std::{collections::BTreeSet, path::Path};

use semver_sage_core::{
    js::{JsRegex, encode_uri_component, group, trim_start},
    re,
};

use super::{
    SourcePage, VersionSource,
    markdown_repo::{MarkdownRepo, file_name, frontmatter_field, github_blob_base, load_markdown_pages, without},
    snapshots::{CommitAt, snapshot_sources},
};
use crate::{
    chunker::github_slug,
    git::{commit_before, git_in, history_clone},
};

const HANDBOOK: &str = "microsoft/TypeScript-Handbook";
const REPO: &str = "microsoft/TypeScript-Website";
const BRANCH: &str = "v2";
const DOCS: &str = "packages/documentation/copy/en";
const OPTIONS: &str = "packages/tsconfig-reference/copy/en/options";
const MIN_MAJOR: u32 = 3;

/// tsconfig option files have no heading: give them one, so each option becomes its own chunk
/// ("TSConfig: Strict Null Checks" › strictNullChecks).
fn tsconfig_option_page(markdown: &str, source_path: &str) -> String {
    let option = without(file_name(source_path), "", ".md");
    let display = frontmatter_field(markdown, "display").unwrap_or_else(|| option.to_owned());
    let body = re!(r"^---\r?\n[\s\S]*?\r?\n---\r?\n").remove_all(markdown);
    format!("# TSConfig: {display}\n\n## {option}\n\n{}", trim_start(&body))
}

/// TypeScript 1 and 2 predate the website repo: the archived TypeScript-Handbook as it stood when
/// 2.0 and 3.0 shipped (npm 2.0.3 and 3.0.1), cited on GitHub at the snapshot commit.
fn handbook_versions(commit_at: CommitAt) -> anyhow::Result<Vec<VersionSource>> {
    snapshot_sources([("1", "2016-09-22"), ("2", "2018-07-30")], commit_at, |version, sha| {
        VersionSource::new(version, HANDBOOK, sha, &["pages"], github_blob_base(HANDBOOK, sha))
    })
}

/// Majors with release notes ("TypeScript 5.0.md"), ascending.
fn majors_with_notes(files: &str) -> BTreeSet<u32> {
    files
        .lines()
        .filter_map(|file| group(&re!(r"TypeScript (\d+)\.\d+\.md$").exec(file)?, 1).parse().ok())
        .filter(|major| *major >= MIN_MAJOR)
        .collect()
}

/// typescriptlang.org only serves the latest docs, so each major is a snapshot of the website repo
/// taken just before the next major's release notes landed (the docs as they stood for 4.9, 5.9,
/// ...); the newest major is the branch head. Every version cites GitHub at its snapshot commit:
/// version-exact links, and page paths stay identical across versions so unchanged text dedupes.
pub fn versions(cache_dir: &Path) -> anyhow::Result<Vec<VersionSource>> {
    let notes = format!("{DOCS}/release-notes/");
    let history = history_clone(cache_dir, REPO, BRANCH)?;
    let majors = majors_with_notes(&git_in(&history, &["ls-tree", "--name-only", BRANCH, &notes])?);

    let handbook = history_clone(cache_dir, HANDBOOK, "master")?;
    let mut versions = handbook_versions(&|before| commit_before(&handbook, "master", before))?;
    for major in &majors {
        let commit = if Some(major) == majors.last() {
            git_in(&history, &["rev-parse", BRANCH])?
        } else {
            let next_notes = format!("{notes}TypeScript {}.0.md", major + 1);
            let added = git_in(
                &history,
                &["log", BRANCH, "--diff-filter=A", "--format=%H", "-1", "--", &next_notes],
            )?;
            if added.is_empty() {
                continue;
            }
            git_in(&history, &["rev-parse", &format!("{added}^")])?
        };
        versions.push(VersionSource::new(major, REPO, &commit, &[DOCS, OPTIONS], github_blob_base(REPO, &commit)));
    }
    Ok(versions)
}

pub fn load_pages(checkout_dir: &Path, source: &VersionSource) -> anyhow::Result<Vec<SourcePage>> {
    let has_handbook_v2 = source.version.parse::<u32>()? >= 4;
    let repo = MarkdownRepo {
        slugify: &|heading, _, _| github_slug(heading),
        preprocess: &|markdown, path| {
            Some(if path.starts_with(OPTIONS) { tsconfig_option_page(&markdown, path) } else { markdown })
        },
        // From 4.x the site serves Handbook v2; v1 pages are deprecated leftovers.
        // File names have spaces ("TypeScript 5.0.md"), so the URL path is percent-encoded.
        to_url_path: &|path, _| {
            let deprecated = has_handbook_v2 && path.contains("/handbook-v1/");
            (!deprecated).then(|| path.split('/').map(encode_uri_component).collect::<Vec<_>>().join("/"))
        },
        ..Default::default()
    };
    load_markdown_pages(checkout_dir, source, &repo)
}

#[cfg(test)]
mod tests {
    use super::{super::testing::*, *};

    #[test]
    fn snapshots_the_handbook_when_2_and_3_shipped() {
        let versions = handbook_versions(&dated).unwrap();
        assert_eq!(labels(&versions), ["1@sha-2016-09-22", "2@sha-2018-07-30"]);
        assert_eq!(
            versions[0].docs_base_url,
            "https://github.com/microsoft/TypeScript-Handbook/blob/sha-2016-09-22/"
        );
    }

    #[test]
    fn finds_the_majors_that_have_release_notes() {
        let files = "x/TypeScript 2.9.md\nx/TypeScript 5.10.md\nx/TypeScript 3.1.md\nx/TypeScript 5.0.md\nx/Overview.md";
        assert_eq!(Vec::from_iter(majors_with_notes(files)), [3, 5]);
    }

    #[test]
    fn turns_an_option_file_into_a_titled_section_named_after_the_option() {
        let markdown =
            "---\ndisplay: \"Strict Null Checks\"\noneline: \"x\"\n---\n\nWhen `strictNullChecks` is `false`...";
        assert_eq!(
            tsconfig_option_page(markdown, "packages/tsconfig-reference/copy/en/options/strictNullChecks.md"),
            "# TSConfig: Strict Null Checks\n\n## strictNullChecks\n\nWhen `strictNullChecks` is `false`..."
        );
    }

    #[test]
    fn encodes_url_paths_and_drops_the_first_handbook_from_4_on() {
        let page = "# T\n\nEnough text to be kept as a chunk of its own by the chunker, really: the shortest ones are dropped.";
        let dir = checkout(&[
            (&format!("{DOCS}/release-notes/TypeScript 5.0.md"), page),
            (&format!("{DOCS}/handbook-v1/Basic Types.md"), page),
        ]);
        let load = |version| load_pages(dir.path(), &VersionSource::new(version, REPO, "x", &[DOCS], "")).unwrap();
        assert_eq!(url_paths(&load(5)), [format!("{DOCS}/release-notes/TypeScript%205.0.md")]);
        assert_eq!(load(3).len(), 2);
    }
}
