use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, anyhow};
use icu_collator::{CollatorBorrowed, options::CollatorOptions};
use semver_sage_core::{
    js::{JsRegex, group, js_regex},
    re,
};

use super::{SourcePage, VersionSource};
use crate::chunker::{ChunkOptions, chunk_markdown};

/// How one site's files become pages.
pub struct MarkdownRepo<'a> {
    /// Turns a heading (with its source path and parent headings) into the anchor id the docs site
    /// generates.
    pub slugify: &'a dyn Fn(&str, &str, &[String]) -> String,
    /// Maps a repo-relative doc path (and its raw content) to its published URL path, or `None` to
    /// skip it.
    pub to_url_path: &'a dyn Fn(&str, &str) -> Option<String>,
    /// Rewrites site-specific markup into plain markdown before chunking; `None` skips the page.
    pub preprocess: &'a dyn Fn(String, &str) -> Option<String>,
    pub extensions: &'a [&'a str],
    pub split_depth: usize,
}

impl Default for MarkdownRepo<'_> {
    fn default() -> Self {
        Self {
            slugify: &|heading, _, _| crate::chunker::kebab_slug(heading),
            to_url_path: &|source_path, _| Some(source_path.to_owned()),
            preprocess: &|markdown, _| Some(markdown),
            extensions: &[".md"],
            split_depth: 3,
        }
    }
}

/// Adds the files under `path` with one of `extensions`; `path` may also be a single file (a README).
/// A folder a version doesn't have holds no files.
fn walk(path: &Path, extensions: &[&str], files: &mut Vec<PathBuf>) -> anyhow::Result<()> {
    if path.is_dir() {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            // Links to folders are not followed: they could loop.
            if entry.file_type()?.is_dir() || !entry.path().is_dir() {
                walk(&entry.path(), extensions, files)?;
            }
        }
    } else if path.is_file() && extensions.iter().any(|ext| path.to_string_lossy().ends_with(ext)) {
        files.push(path.to_owned());
    }
    Ok(())
}

pub fn read(path: &Path) -> anyhow::Result<String> {
    let bytes = fs::read(path).with_context(|| format!("can't read {}", path.display()))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Loads every markdown page under the source's paths: the common case for docs repos.
pub fn load_markdown_pages(
    checkout_dir: &Path,
    source: &VersionSource,
    repo: &MarkdownRepo,
) -> anyhow::Result<Vec<SourcePage>> {
    let mut files = Vec::new();
    for path in &source.paths {
        walk(&checkout_dir.join(path), repo.extensions, &mut files)?;
    }
    let mut files: Vec<(String, PathBuf)> = files
        .into_iter()
        .map(|file| {
            let relative = file.strip_prefix(checkout_dir)?.to_string_lossy().replace('\\', "/");
            Ok((relative, file))
        })
        .collect::<anyhow::Result<_>>()?;
    // Alphabetical as people read it ("_toc" before "about", "Zlib" after "url"): when two files hold
    // the same chunk, the last one is cited.
    let collator = CollatorBorrowed::try_new(icu_locale_core::locale!("en").into(), CollatorOptions::default())
        .map_err(|err| anyhow!("collation data: {err}"))?;
    files.sort_by(|(a, _), (b, _)| collator.compare(a, b));

    let mut pages = Vec::new();
    for (source_path, file) in files {
        let raw = read(&file)?;
        let Some(url_path) = (repo.to_url_path)(&source_path, &raw) else { continue };
        let Some(markdown) = (repo.preprocess)(raw, &source_path) else { continue };
        let slugify = |heading: &str, parents: &[String]| (repo.slugify)(heading, &source_path, parents);
        let chunks =
            chunk_markdown(&markdown, &ChunkOptions { split_depth: repo.split_depth, ..ChunkOptions::new(&slugify) });
        if !chunks.is_empty() {
            pages.push(SourcePage { source_path, url_path, chunks });
        }
    }
    Ok(pages)
}

/// "src/guide/essentials/computed.md" minus "src/" -> "guide/essentials/computed.html"
pub fn html_url_path(source_path: &str, prefix: &str) -> String {
    let path = without(source_path, prefix, ".md");
    match path.strip_suffix("index") {
        Some(folder) if folder.is_empty() || folder.ends_with('/') => folder.to_owned(),
        _ => format!("{path}.html"),
    }
}

/// `path` without `prefix` and `suffix`, each only if it is there.
pub fn without<'p>(path: &'p str, prefix: &str, suffix: &str) -> &'p str {
    let path = path.strip_prefix(prefix).unwrap_or(path);
    path.strip_suffix(suffix).unwrap_or(path)
}

pub fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// A frontmatter field, e.g. `permalink: docs/hooks-intro.html`.
pub fn frontmatter_field(markdown: &str, field: &str) -> Option<String> {
    let frontmatter = re!(r"^---\r?\n([\s\S]*?)\r?\n---").exec(markdown)?;
    let value = js_regex(&format!(r#"^{field}:\s*['"]?(.+?)['"]?\s*$"#), "m");
    Some(group(&value.exec(group(&frontmatter, 1))?, 1).to_owned())
}

/// "1.getting-started/02.installation.md" -> "getting-started/installation" (Nuxt, Svelte, Next.js).
pub fn strip_order_prefixes(path: &str) -> String {
    let path = re!(r"\.mdx?$").remove_all(path);
    let segments: Vec<&str> = path
        .split('/')
        .map(|segment| {
            let name = segment.trim_start_matches(|c: char| c.is_ascii_digit());
            if name.len() < segment.len() { name.strip_prefix(['.', '-']).unwrap_or(segment) } else { segment }
        })
        .collect();
    without_index(&segments.join("/")).to_owned()
}

/// "routing/index" -> "routing", "index" -> "".
pub fn without_index(path: &str) -> &str {
    match path.strip_suffix("index") {
        Some("") => "",
        Some(folder) => folder.strip_suffix('/').unwrap_or(path),
        None => path,
    }
}

/// Docs without a versioned site: cite the file on GitHub at the exact release tag.
pub fn github_blob_base(repo: &str, reference: &str) -> String {
    format!("https://github.com/{repo}/blob/{reference}/")
}

#[cfg(test)]
mod tests {
    use super::{super::testing::*, *};

    #[test]
    fn paths_lose_their_order_prefixes_and_index() {
        assert_eq!(strip_order_prefixes("1.getting-started/02.installation.md"), "getting-started/installation");
        assert_eq!(strip_order_prefixes("02-app/index.mdx"), "app");
        assert_eq!(strip_order_prefixes("index.md"), "");
        assert_eq!(strip_order_prefixes("2fa/reindex.md"), "2fa/reindex");
        assert_eq!(html_url_path("src/api/index.md", "src/"), "api/");
        assert_eq!(html_url_path("src/index.md", "src/"), "");
        assert_eq!(html_url_path("src/reindex.md", "src/"), "reindex.html");
    }

    #[test]
    fn frontmatter_fields_are_unquoted_and_accept_windows_line_ends() {
        assert_eq!(
            frontmatter_field("---\r\nid: x\r\npermalink: 'docs/a.html'\r\n---\r\n", "permalink").as_deref(),
            Some("docs/a.html")
        );
        assert_eq!(frontmatter_field("---\ntitle: x\n---\n", "permalink"), None);
        assert_eq!(frontmatter_field("permalink: x", "permalink"), None);
    }

    #[test]
    fn loads_files_in_reading_order_whatever_their_encoding() {
        let text = "# T\n\nEnough text to be kept as a chunk of its own by the chunker, really: the shortest ones are dropped.";
        let dir =
            checkout(&[("docs/Zlib.md", text), ("docs/_toc.md", text), ("docs/url.md", text), ("docs/x.txt", text)]);
        std::fs::write(dir.path().join("docs/latin1.md"), [text.as_bytes(), b" \xE9t\xE9"].concat()).unwrap();
        let source = VersionSource::new("1", "a/b", "main", &["docs", "missing"], "");
        let pages = load_markdown_pages(dir.path(), &source, &MarkdownRepo::default()).unwrap();
        assert_eq!(url_paths(&pages), ["docs/_toc.md", "docs/latin1.md", "docs/url.md", "docs/Zlib.md"]);
        assert!(pages[1].chunks[0].text.ends_with('\u{FFFD}'));
    }
}
