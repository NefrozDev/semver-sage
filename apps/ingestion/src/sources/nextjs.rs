use std::path::Path;

use semver_sage_core::{js::JsRegex, re, retriever::SOURCE_PLACEHOLDER};

use super::{
    SourcePage, VersionSource,
    markdown_repo::{MarkdownRepo, github_blob_base, load_markdown_pages, without_index},
};
use crate::{
    chunker::github_slug,
    git::{ReleaseTag, latest_per_major, list_release_tags},
};

const REPO: &str = "vercel/next.js";
/// The docs moved into the repo (`docs/`) during 9.x; before that, the README was the documentation.
const FIRST_DOCS_FOLDER_MAJOR: u32 = 9;
/// Same URL path for every README so unchanged sections dedupe across majors.
const README_URL_PATH: &str = "readme";

/// Where each major's README lives (the file was renamed, then moved with the monorepo in 8).
fn readme_path(major: u32) -> &'static str {
    match major {
        8 => "packages/next/README.md",
        1 | 7 => "README.md",
        _ => "readme.md",
    }
}

/// nextjs.org keeps versioned docs from 13 on and the newest major at /docs; older ones are on GitHub.
fn docs_base_url(tag: &ReleaseTag, latest: u32) -> String {
    match tag.major {
        major if major == latest => "https://nextjs.org/docs/".to_owned(),
        major if major >= 13 => format!("https://nextjs.org/docs/{major}/"),
        _ => github_blob_base(REPO, &tag.tag),
    }
}

/// Next.js docs: the README for 1–8, then vercel/next.js `docs/`, at the newest release of each major.
fn release_versions(tags: &[ReleaseTag]) -> Vec<VersionSource> {
    let tags = latest_per_major(tags, |t| t.major >= 1);
    let latest = tags.last().map_or(0, |t| t.major);
    tags.iter()
        .map(|t| {
            let (path, base) = if t.major < FIRST_DOCS_FOLDER_MAJOR {
                (readme_path(t.major), github_blob_base(REPO, &t.tag) + SOURCE_PLACEHOLDER)
            } else {
                ("docs", docs_base_url(t, latest))
            };
            VersionSource::new(t.major, REPO, &t.tag, &[path], base)
        })
        .collect()
}

pub fn versions() -> anyhow::Result<Vec<VersionSource>> {
    Ok(release_versions(&list_release_tags(REPO, "")?))
}

/// "docs/02-app/01-building-your-application/01-routing/index.mdx" -> "app/building-your-application/routing"
fn url_path(source_path: &str) -> String {
    let path = re!(r"\.mdx?$").remove_all(source_path.strip_prefix("docs/").unwrap_or(source_path));
    let segments: Vec<String> = path.split('/').map(|segment| re!(r"^\d+-").remove_all(segment)).collect();
    without_index(&segments.join("/")).to_owned()
}

/// Pages-router files with `source:` are generated copies of app-router pages: skip them.
/// App-router pages hide <PagesOnly> blocks (and vice versa), and code "switchers" repeat every
/// TypeScript example in JavaScript: keep only the TypeScript one.
fn clean_mdx(markdown: &str, source_path: &str) -> Option<String> {
    let frontmatter = markdown.split("\n---\n").next().unwrap_or_default();
    if re!(r"^---\n[\s\S]*?^source:", "m").test(&format!("{frontmatter}\n")) {
        return None;
    }
    let is_pages_router = re!(r"(^|\/)\d*-?pages\/").test(source_path.strip_prefix("docs/").unwrap_or(source_path));
    let hidden =
        if is_pages_router { re!(r"<AppOnly>[\s\S]*?<\/AppOnly>") } else { re!(r"<PagesOnly>[\s\S]*?<\/PagesOnly>") };
    let text = hidden.remove_all(markdown);
    Some(re!(r"^```(?:jsx?|js)\b[^\n]*\bswitcher\b[^\n]*\n[\s\S]*?^```\s*$", "m").remove_all(&text))
}

pub fn load_pages(checkout_dir: &Path, source: &VersionSource) -> anyhow::Result<Vec<SourcePage>> {
    let on_github = source.cited_on_github();
    let repo = if source.paths.iter().any(|p| p.to_lowercase().ends_with("readme.md")) {
        MarkdownRepo {
            split_depth: 4,
            slugify: &|heading, _, _| github_slug(heading),
            // The README has no title of its own.
            preprocess: &|markdown, _| Some(format!("# Next.js\n\n{markdown}")),
            to_url_path: &|_, _| Some(README_URL_PATH.to_owned()),
            ..Default::default()
        }
    } else {
        MarkdownRepo {
            extensions: &[".md", ".mdx"],
            preprocess: &|markdown, path| clean_mdx(&markdown, path),
            to_url_path: &|path, _| {
                if re!(r"(^|\/)(\d+-)?community\/").test(path) {
                    return None;
                }
                Some(if on_github { path.to_owned() } else { url_path(path) })
            },
            ..Default::default()
        }
    };
    load_markdown_pages(checkout_dir, source, &repo)
}

#[cfg(test)]
mod tests {
    use super::{super::testing::*, *};
    use crate::git::release;

    #[test]
    fn follows_the_readme_then_the_docs_folder_and_the_hosted_versions() {
        let versions = release_versions(&["2.4.9", "8.1.0", "12.3.4", "14.2.5", "16.0.1"].map(release));
        let all: Vec<_> = versions.iter().map(|v| (&*v.version, &*v.paths[0], &*v.docs_base_url)).collect();
        assert_eq!(
            all,
            [
                ("2", "readme.md", "https://github.com/vercel/next.js/blob/v2.4.9/{source}"),
                ("8", "packages/next/README.md", "https://github.com/vercel/next.js/blob/v8.1.0/{source}"),
                ("12", "docs", "https://github.com/vercel/next.js/blob/v12.3.4/"),
                ("14", "docs", "https://nextjs.org/docs/14/"),
                ("16", "docs", "https://nextjs.org/docs/"),
            ]
        );
        assert_eq!([1, 2, 6, 7].map(readme_path), ["README.md", "readme.md", "readme.md", "README.md"]);
    }

    #[test]
    fn url_paths_drop_ordering_prefixes_extensions_and_index_pages() {
        assert_eq!(
            url_path("docs/02-app/01-building-your-application/01-routing/03-linking-and-navigating.mdx"),
            "app/building-your-application/routing/linking-and-navigating"
        );
        assert_eq!(url_path("docs/01-app/01-getting-started/index.mdx"), "app/getting-started");
    }

    const APP: &str = "docs/02-app/01-building-your-application/page.mdx";

    #[test]
    fn skips_generated_pages_router_copies() {
        assert_eq!(clean_mdx("---\ntitle: Redirecting\nsource: app/x\n---\n\nbody", "docs/03-pages/a.mdx"), None);
        assert!(clean_mdx("---\ntitle: x\n---\n\nsource: y", APP).is_some());
    }

    #[test]
    fn keeps_only_the_content_for_the_router_the_page_belongs_to() {
        let markdown = "Both\n<AppOnly>App text</AppOnly>\n<PagesOnly>Pages text</PagesOnly>";
        let app = clean_mdx(markdown, APP).unwrap();
        assert!(app.contains("App text") && !app.contains("Pages text"));
        assert!(!clean_mdx(markdown, "docs/03-pages/01-x/page.mdx").unwrap().contains("App text"));
    }

    #[test]
    fn keeps_the_typescript_side_of_code_switchers() {
        let markdown = "```tsx filename=\"app/page.tsx\" switcher\nexport default function Page(): JSX.Element {}\n```\n\n\
                        ```jsx filename=\"app/page.js\" switcher\nexport default function Page() {}\n```";
        let out = clean_mdx(markdown, APP).unwrap();
        assert!(out.contains("page.tsx") && !out.contains("page.js\""), "{out}");
    }

    #[test]
    fn reads_the_readme_as_one_page_with_a_stable_url_path_and_github_anchors() {
        let readme = "[![Next.js](https://example.com/logo.png)](https://nextjs.org)\n\n## How to use\n\n#### With `<Link>`\n\n\
                      Client-side transitions between routes can be enabled via a `<Link>` component.";
        let dir = checkout(&[("readme.md", readme)]);
        let pages = load_pages(dir.path(), &release_versions(&[release("5.1.0")])[0]).unwrap();
        assert_eq!(url_paths(&pages), ["readme"]);
        assert!(outline(&pages[0]).contains(&("Next.js", "How to use > With <Link>", Some("with-link"))));
    }
}
