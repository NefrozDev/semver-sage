use std::path::Path;

use semver_sage_core::{
    js::{JsRegex, group},
    re,
};
use serde_yaml_ng::Value;

use super::{
    SourcePage, VersionSource,
    markdown_repo::{MarkdownRepo, file_name, load_markdown_pages},
};
use crate::git::{ReleaseTag, latest_per_major, latest_per_minor, list_release_tags};

const REPO: &str = "nodejs/node";
const LAST_IOJS_MAJOR: u32 = 3;
/// Node 0.2 documents the whole API on one page.
const SINGLE_PAGE_API: &str = "doc/api.markdown";

/// Before io.js, stable Node lines were the even 0.x minors; 0.2 is the first with API docs.
fn is_legacy_stable_line(tag: &ReleaseTag) -> bool {
    tag.major == 0 && tag.minor >= 2 && tag.minor.is_multiple_of(2)
}

/// "doc/api/child_process.markdown" -> "child_process"
fn page_name(source_path: &str) -> &str {
    let name = file_name(source_path);
    name.strip_suffix(".md").or_else(|| name.strip_suffix(".markdown")).unwrap_or(name)
}

fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        _ => None,
    }
}

/// One value or a list, as "v17.5.0, v16.15.0"; `None` when absent or empty.
fn list(value: Option<&Value>) -> Option<String> {
    let text = match value? {
        Value::Sequence(values) => values.iter().filter_map(scalar).collect::<Vec<_>>().join(", "),
        value => scalar(value)?,
    };
    (!text.is_empty()).then_some(text)
}

fn render_yaml(yaml: &str) -> String {
    // Metadata that isn't valid YAML is dropped like any other comment.
    let Ok(meta) = serde_yaml_ng::from_str::<Value>(yaml) else { return String::new() };
    let mut lines: Vec<String> = [
        ("added", "Added in"),
        ("deprecated", "Deprecated since"),
        ("removed", "Removed in"),
        ("napiVersion", "N-API version"),
    ]
    .iter()
    .filter_map(|(key, label)| Some(format!("*{label}: {}*", list(meta.get(key))?)))
    .collect();
    let changes: Vec<String> = meta
        .get("changes")
        .and_then(Value::as_sequence)
        .into_iter()
        .flatten()
        .filter_map(|change| {
            let description = re!(r"\s+").replace_all_with(&list(change.get("description"))?, |_| " ".to_owned());
            Some(format!("- {}: {description}", list(change.get("version"))?))
        })
        .collect();
    if !changes.is_empty() {
        lines.extend([String::new(), "History:".to_owned()]);
        lines.extend(changes);
    }
    if lines.is_empty() { String::new() } else { format!("\n{}\n", lines.join("\n")) }
}

/// Node keeps API history in `<!-- YAML ... -->` comments. Render them like nodejs.org does
/// ("Added in: v17.5.0" plus a history list) so "since when?" questions can be answered.
fn render_metadata(markdown: &str) -> String {
    let text = re!(r"<!--[ \t]*YAML[ \t]*\n([\s\S]*?)-->").replace_all_with(markdown, |c| render_yaml(group(c, 1)));
    let text = re!(r"<!--\s*introduced_in=(v[\d.]+)\s*-->")
        .replace_all_with(&text, |c| format!("*Introduced in: {}*", group(c, 1)));
    // Reference-style link definitions at the end of each page are noise for retrieval.
    re!(r"^\[[^\]\n]+\]:[ \t]+\S.*$", "m").remove_all(&text)
}

/// nodejs.org's stable "legacy" anchors: "fs" + "`fs.readFile(path[, options])`" -> "fs_fs_readfile_path_options".
fn legacy_id(heading: &str, source_path: &str) -> String {
    let slug = re!(r"[^a-z0-9]+").replace_all_with(&heading.to_lowercase(), |_| "_".to_owned());
    format!("{}_{}", page_name(source_path).replace('-', "_"), slug.trim_matches('_'))
}

/// Node.js API docs from nodejs/node `doc/api`: the stable 0.x lines (0.2 to 0.12), then the newest
/// release of every major since 1. Majors 1–3 were io.js (the fork that merged back as Node 4); their
/// docs are cited on iojs.org.
fn release_versions(tags: &[ReleaseTag]) -> Vec<VersionSource> {
    let lines = [latest_per_minor(tags, is_legacy_stable_line), latest_per_major(tags, |t| t.major >= 1)].concat();
    lines
        .iter()
        .map(|ReleaseTag { tag, major, minor, .. }| {
            let version = if *major == 0 { format!("0.{minor}") } else { major.to_string() };
            let path = if version == "0.2" { SINGLE_PAGE_API } else { "doc/api" };
            let base = if (1..=LAST_IOJS_MAJOR).contains(major) {
                format!("https://iojs.org/dist/{tag}/doc/")
            } else {
                format!("https://nodejs.org/docs/{tag}/")
            };
            VersionSource::new(version, REPO, tag, &[path], base)
        })
        .collect()
}

pub fn versions() -> anyhow::Result<Vec<VersionSource>> {
    Ok(release_versions(&list_release_tags(REPO, "")?))
}

pub fn load_pages(checkout_dir: &Path, source: &VersionSource) -> anyhow::Result<Vec<SourcePage>> {
    let repo = MarkdownRepo {
        // io.js and early Node used ".markdown"
        extensions: &[".md", ".markdown"],
        // Methods live at h3/h4 ("Class: FileHandle" > "filehandle.read()").
        split_depth: 4,
        slugify: &|heading, path, _| legacy_id(heading, path),
        preprocess: &|markdown, _| Some(render_metadata(&markdown)),
        // "doc/api/fs.md" -> "api/fs.html"; Node 0.2's single page is "api.html"
        to_url_path: &|path, _| match page_name(path) {
            _ if path == SINGLE_PAGE_API => Some("api.html".to_owned()),
            "index" | "all" | "_toc" => None,
            name => Some(format!("api/{name}.html")),
        },
    };
    load_markdown_pages(checkout_dir, source, &repo)
}

#[cfg(test)]
mod tests {
    use super::{super::testing::*, *};
    use crate::git::release;

    fn versions() -> Vec<VersionSource> {
        release_versions(
            &[
                "0.1.104", "0.2.6", "0.3.8", "0.4.12", "0.6.21", "0.8.28", "0.9.12", "0.10.47", "0.10.48", "0.11.16",
                "0.12.18", "1.8.4", "3.3.1", "4.9.1", "22.11.0",
            ]
            .map(release),
        )
    }

    #[test]
    fn indexes_the_stable_0x_lines_then_one_release_per_major_oldest_first() {
        assert_eq!(
            labels(&versions()),
            [
                "0.2@v0.2.6",
                "0.4@v0.4.12",
                "0.6@v0.6.21",
                "0.8@v0.8.28",
                "0.10@v0.10.48",
                "0.12@v0.12.18",
                "1@v1.8.4",
                "3@v3.3.1",
                "4@v4.9.1",
                "22@v22.11.0"
            ]
        );
    }

    #[test]
    fn cites_io_js_majors_on_iojs_org_and_everything_else_on_nodejs_org() {
        let base = |version: &str| versions().into_iter().find(|v| v.version == version).unwrap().docs_base_url;
        assert_eq!(base("0.12"), "https://nodejs.org/docs/v0.12.18/");
        assert_eq!(base("1"), "https://iojs.org/dist/v1.8.4/doc/");
        assert_eq!(base("3"), "https://iojs.org/dist/v3.3.1/doc/");
        assert_eq!(base("4"), "https://nodejs.org/docs/v4.9.1/");
    }

    #[test]
    fn reads_the_single_page_api_then_one_page_per_module_without_the_index() {
        let text = "Reads the entire contents of a file asynchronously and calls back with the data.";
        let dir = checkout(&[
            ("doc/api.markdown", &format!("## fs.readFile(filename, [callback])\n\n{text}")),
            ("doc/api/fs.markdown", &format!("## fs.readFile(filename, [encoding], [callback])\n\n{text}")),
            ("doc/api/_toc.markdown", &format!("## Table of contents\n\n{text}")),
        ]);
        let versions = versions();
        assert_eq!(url_paths(&load_pages(dir.path(), &versions[0]).unwrap()), ["api.html"]);
        assert_eq!(url_paths(&load_pages(dir.path(), &versions[1]).unwrap()), ["api/fs.html"]);
    }

    #[test]
    fn renders_yaml_history_like_nodejs_org() {
        let out = render_metadata(
            "## `fetch`\n\n<!-- YAML\nadded:\n  - v17.5.0\n  - v16.15.0\nchanges:\n  - version:\n    - v21.0.0\n    \
             pr-url: https://github.com/nodejs/node/pull/45684\n    description: No longer\n                 experimental.\n-->\n\n\
             A browser-compatible implementation of [`fetch()`][].\n\n[`fetch()`]: https://developer.mozilla.org/en-US/docs/Web/API/fetch",
        );
        assert!(out.contains("*Added in: v17.5.0, v16.15.0*"), "{out}");
        assert!(out.contains("History:\n- v21.0.0: No longer experimental."), "{out}");
        assert!(!out.contains("developer.mozilla.org"), "{out}");
    }

    #[test]
    fn reads_numbers_and_drops_broken_metadata() {
        assert_eq!(render_metadata("<!-- YAML\nnapiVersion: 3\n-->"), "\n*N-API version: 3*\n");
        assert_eq!(render_metadata("a<!-- YAML\nadded: [\n-->b"), "ab");
        assert_eq!(render_metadata("<!--introduced_in=v0.10.0-->"), "*Introduced in: v0.10.0*");
    }

    #[test]
    fn anchors_match_the_ones_nodejs_org_kept_stable_since_v14() {
        for (heading, path, id) in [
            ("fs.readFile(path[, options], callback)", "doc/api/fs.md", "fs_fs_readfile_path_options_callback"),
            ("Class: fs.Dir", "doc/api/fs.md", "fs_class_fs_dir"),
            (
                "Asynchronous process creation",
                "doc/api/child_process.md",
                "child_process_asynchronous_process_creation",
            ),
        ] {
            assert_eq!(legacy_id(heading, path), id);
        }
    }
}
