use std::path::Path;

use semver_sage_core::{
    js::{JsRegex, group},
    re,
};

use super::{
    SourcePage, VersionSource,
    markdown_repo::{MarkdownRepo, file_name, github_blob_base, load_markdown_pages, without},
};
use crate::chunker::github_slug;

const REPO: &str = "expressjs/expressjs.com";
/// Express 1 and 2 shipped their docs in the framework repo (`docs/*.md`), at their last tag.
const LEGACY_REPO: &str = "expressjs/express";
const LEGACY_TAGS: [(&str, &str); 2] = [("1", "1.0.8"), ("2", "2.5.11")];

/// Titles of the legacy doc pages (the files have none); contributing and screencasts are skipped.
fn legacy_title(source_path: &str) -> Option<&'static str> {
    match without(file_name(source_path), "", ".md") {
        "index" => Some("Express"),
        "guide" => Some("Guide"),
        "migrate" => Some("Migration"),
        "executable" => Some("Executable"),
        "applications" => Some("Applications"),
        _ => None,
    }
}

/// expressjs.com keeps every major from 3 side by side on main: API references in
/// src/content/api/<v>x (3.x, 4.x, 5.x) and guides in src/content/docs/en/<v>x (4.x, 5.x). English only.
pub fn versions() -> Vec<VersionSource> {
    let site = |major, paths| VersionSource::new(major, REPO, "main", paths, "https://expressjs.com/");
    LEGACY_TAGS
        .iter()
        .map(|(major, tag)| VersionSource::new(major, LEGACY_REPO, tag, &["docs"], github_blob_base(LEGACY_REPO, tag)))
        .chain([
            site("3", &["src/content/api/3x"]),
            site("4", &["src/content/api/4x", "src/content/docs/en/4x"]),
            site("5", &["src/content/api/5x", "src/content/docs/en/5x"]),
        ])
        .collect()
}

/// Astro MDX: drop component imports (outside code).
fn clean_mdx(markdown: &str) -> String {
    let mut in_fence = false;
    let kept: Vec<&str> = markdown
        .split('\n')
        .filter(|line| {
            if re!(r"^\s*```").test(line) {
                in_fence = !in_fence;
            }
            in_fence || !re!(r#"^import\s.+\sfrom\s+['"].+['"];?\s*$"#).test(line)
        })
        .collect();
    kept.join("\n")
}

/// "src/content/api/5x/api/request/index.mdx" -> "en/5x/api/request/",
/// "src/content/docs/en/4x/guide/routing.mdx" -> "en/4x/guide/routing/"
fn url_path(source_path: &str) -> Option<String> {
    let path = re!(r"^src\/content\/(?:api|docs\/en)\/(\dx)\/(.+?)(?:\/index)?\.mdx?$").exec(source_path)?;
    Some(format!("en/{}/{}/", group(&path, 1), group(&path, 2)))
}

pub fn load_pages(checkout_dir: &Path, source: &VersionSource) -> anyhow::Result<Vec<SourcePage>> {
    let slugify = |heading: &str, _: &str, _: &[String]| github_slug(heading);
    let repo = if source.repo == LEGACY_REPO {
        MarkdownRepo {
            slugify: &slugify,
            preprocess: &|markdown, path| Some(format!("# {}\n\n{markdown}", legacy_title(path)?)),
            // Cited on GitHub at the tag: "docs/guide.md"
            to_url_path: &|path, _| legacy_title(path).map(|_| path.to_owned()),
            ..Default::default()
        }
    } else {
        MarkdownRepo {
            extensions: &[".md", ".mdx"],
            slugify: &slugify,
            preprocess: &|markdown, _| Some(clean_mdx(&markdown)),
            to_url_path: &|path, _| url_path(path),
            ..Default::default()
        }
    };
    load_markdown_pages(checkout_dir, source, &repo)
}

#[cfg(test)]
mod tests {
    use super::{super::testing::*, *};

    #[test]
    fn maps_files_to_expressjs_com_routes() {
        for (path, url) in [
            ("src/content/api/5x/api/request/index.mdx", "en/5x/api/request/"),
            ("src/content/api/3x/api.mdx", "en/3x/api/"),
            ("src/content/docs/en/4x/guide/routing.mdx", "en/4x/guide/routing/"),
        ] {
            assert_eq!(url_path(path).as_deref(), Some(url));
        }
    }

    #[test]
    fn drops_component_imports_but_not_code() {
        let markdown =
            "import Alert from '@components/Alert.astro';\nText\n```js\nimport express from 'express';\n```";
        assert_eq!(clean_mdx(markdown), "Text\n```js\nimport express from 'express';\n```");
    }

    #[test]
    fn indexes_1_and_2_from_the_framework_repo_then_3_to_5_from_the_site() {
        let versions = versions();
        let all: Vec<_> =
            versions.iter().map(|v| (&*v.version, &*v.repo, &*v.reference, &*v.docs_base_url)).collect();
        assert_eq!(
            all,
            [
                ("1", LEGACY_REPO, "1.0.8", "https://github.com/expressjs/express/blob/1.0.8/"),
                ("2", LEGACY_REPO, "2.5.11", "https://github.com/expressjs/express/blob/2.5.11/"),
                ("3", REPO, "main", "https://expressjs.com/"),
                ("4", REPO, "main", "https://expressjs.com/"),
                ("5", REPO, "main", "https://expressjs.com/"),
            ]
        );
    }

    #[test]
    fn titles_each_legacy_page_and_skips_contributing_notes_and_screencasts() {
        let text = "Express supports the following shortcut methods for routing, mapping HTTP verbs to handlers.";
        let dir = checkout(&[
            ("docs/guide.md", &format!("### Routing\n\n{text}")),
            ("docs/contrib.md", &format!("### Contributing\n\n{text}")),
            ("docs/screencasts.md", &format!("### Screencasts\n\n{text}")),
        ]);
        let pages = load_pages(dir.path(), &versions()[1]).unwrap();
        assert_eq!(url_paths(&pages), ["docs/guide.md"]);
        assert_eq!(outline(&pages[0]), [("Guide", "Routing", Some("routing"))]);
    }
}
