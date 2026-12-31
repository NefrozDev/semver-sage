//! One module per framework: which docs versions exist, and how their files become pages.

mod angular;
mod express;
mod markdown_repo;
mod nestjs;
mod nextjs;
mod node;
mod nuxt;
mod react;
mod snapshots;
mod svelte;
mod typescript;
mod vue;

use std::path::Path;

use semver_sage_core::Framework;

use crate::chunker::PageChunk;

/// One docs version: where to fetch it and where it is published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionSource {
    /// Version label as indexed, e.g. "2" or "20.11".
    pub version: String,
    /// GitHub "owner/name".
    pub repo: String,
    /// Git tag, branch or commit holding this version's docs.
    pub reference: String,
    /// Folders or single files to check out (sparse) and read, relative to the repo root.
    pub paths: Vec<String>,
    /// Citation URL = docs_base_url + page url_path.
    pub docs_base_url: String,
}

impl VersionSource {
    fn new(
        version: impl ToString,
        repo: &str,
        reference: &str,
        paths: &[&str],
        docs_base_url: impl Into<String>,
    ) -> Self {
        Self {
            version: version.to_string(),
            repo: repo.to_owned(),
            reference: reference.to_owned(),
            paths: paths.iter().map(|p| (*p).to_owned()).collect(),
            docs_base_url: docs_base_url.into(),
        }
    }

    fn cited_on_github(&self) -> bool {
        self.docs_base_url.starts_with("https://github.com/")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourcePage {
    /// Path of the file in the repo.
    pub source_path: String,
    /// Path appended to `docs_base_url` (no anchor).
    pub url_path: String,
    pub chunks: Vec<PageChunk>,
}

/// Versions to index, ascending. May look up release tags, so new releases are picked up.
/// `cache_dir` is where git checkouts and history clones are kept.
pub fn versions(framework: Framework, cache_dir: &Path) -> anyhow::Result<Vec<VersionSource>> {
    match framework {
        Framework::Angular => angular::versions(),
        Framework::Express => Ok(express::versions()),
        Framework::NestJs => nestjs::versions(cache_dir),
        Framework::NextJs => nextjs::versions(),
        Framework::Node => node::versions(),
        Framework::Nuxt => nuxt::versions(cache_dir),
        Framework::React => react::versions(cache_dir),
        Framework::Svelte => svelte::versions(cache_dir),
        Framework::TypeScript => typescript::versions(cache_dir),
        Framework::Vue => Ok(vue::versions()),
    }
}

/// Reads and chunks every docs page from a checkout of `source`.
pub fn load_pages(
    framework: Framework,
    checkout_dir: &Path,
    source: &VersionSource,
) -> anyhow::Result<Vec<SourcePage>> {
    match framework {
        Framework::Angular => angular::load_pages(checkout_dir, source),
        Framework::Express => express::load_pages(checkout_dir, source),
        Framework::NestJs => nestjs::load_pages(checkout_dir, source),
        Framework::NextJs => nextjs::load_pages(checkout_dir, source),
        Framework::Node => node::load_pages(checkout_dir, source),
        Framework::Nuxt => nuxt::load_pages(checkout_dir, source),
        Framework::React => react::load_pages(checkout_dir, source),
        Framework::Svelte => svelte::load_pages(checkout_dir, source),
        Framework::TypeScript => typescript::load_pages(checkout_dir, source),
        Framework::Vue => vue::load_pages(checkout_dir, source),
    }
}

#[cfg(test)]
mod testing {
    use super::*;

    /// A temporary checkout holding `files` (path, content).
    pub fn checkout(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, content) in files {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        dir
    }

    /// Stands in for a history clone: names the commit after the date asked for.
    pub fn dated(before: &str) -> anyhow::Result<String> {
        Ok(format!("sha-{before}"))
    }

    pub fn url_paths(pages: &[SourcePage]) -> Vec<&str> {
        pages.iter().map(|p| p.url_path.as_str()).collect()
    }

    /// "4@v4.9.1"
    pub fn labels(versions: &[VersionSource]) -> Vec<String> {
        versions.iter().map(|v| format!("{}@{}", v.version, v.reference)).collect()
    }

    /// (page title, section, anchor) of each chunk.
    pub fn outline(page: &SourcePage) -> Vec<(&str, &str, Option<&str>)> {
        page.chunks.iter().map(|c| (c.page_title.as_str(), c.section.as_str(), c.anchor.as_deref())).collect()
    }
}
