use std::path::Path;

use semver_sage_core::retriever::SOURCE_PLACEHOLDER;

use super::{
    SourcePage, VersionSource,
    markdown_repo::{MarkdownRepo, github_blob_base, html_url_path, load_markdown_pages},
};
use crate::chunker::{hexo_slug, kebab_slug};

const REPO: &str = "vuejs/vuejs.org";

/// Vue 0.x and 1 docs live on branches of vuejs/vuejs.org and Vue 2 in vuejs/v2.vuejs.org (all
/// Hexo), Vue 3 in vuejs/docs (VitePress). Each only carries its latest docs, so they're indexed as
/// 0.x minors (in `source/`; 0.11 and 0.12 still have a site) and majors "1", "2" and "3".
pub fn versions() -> Vec<VersionSource> {
    let legacy =
        |version, base: &str| VersionSource::new(version, REPO, version, &["source/guide", "source/api"], base);
    vec![
        legacy("0.10", &(github_blob_base(REPO, "0.10") + SOURCE_PLACEHOLDER)),
        legacy("0.11", "https://011.vuejs.org/"),
        legacy("0.12", "https://012.vuejs.org/"),
        VersionSource::new(1, REPO, "1.0", &["src/guide", "src/api"], "https://v1.vuejs.org/"),
        VersionSource::new(
            2,
            "vuejs/v2.vuejs.org",
            "master",
            &["src/v2/guide", "src/v2/api", "src/v2/style-guide", "src/v2/cookbook"],
            "https://v2.vuejs.org/",
        ),
        VersionSource::new(
            3,
            "vuejs/docs",
            "main",
            &["src/guide", "src/api", "src/style-guide", "src/glossary"],
            "https://vuejs.org/",
        ),
    ]
}

pub fn load_pages(checkout_dir: &Path, source: &VersionSource) -> anyhow::Result<Vec<SourcePage>> {
    let is_hexo = source.version != "3";
    let repo = MarkdownRepo {
        slugify: &|heading, _, _| if is_hexo { hexo_slug(heading) } else { kebab_slug(heading) },
        // v0.x: "source/guide/computed.md" -> "guide/computed.html"
        // v1: "src/guide/computed.md" -> "guide/computed.html"
        // v2: "src/v2/guide/computed.md" -> "v2/guide/computed.html"
        // v3: "src/guide/essentials/computed.md" -> "guide/essentials/computed.html"
        to_url_path: &|path, _| Some(html_url_path(path, if path.starts_with("source/") { "source/" } else { "src/" })),
        ..Default::default()
    };
    load_markdown_pages(checkout_dir, source, &repo)
}

#[cfg(test)]
mod tests {
    use super::{super::testing::*, *};

    #[test]
    fn indexes_0_10_to_3_in_order_each_cited_on_its_own_site() {
        let versions = versions();
        let all: Vec<_> = versions.iter().map(|v| (&*v.version, &*v.repo, &*v.reference, &*v.docs_base_url)).collect();
        assert_eq!(
            all,
            [
                ("0.10", REPO, "0.10", "https://github.com/vuejs/vuejs.org/blob/0.10/{source}"),
                ("0.11", REPO, "0.11", "https://011.vuejs.org/"),
                ("0.12", REPO, "0.12", "https://012.vuejs.org/"),
                ("1", REPO, "1.0", "https://v1.vuejs.org/"),
                ("2", "vuejs/v2.vuejs.org", "master", "https://v2.vuejs.org/"),
                ("3", "vuejs/docs", "main", "https://vuejs.org/"),
            ]
        );
    }

    #[test]
    fn maps_0x_files_to_the_same_routes_as_the_later_sites() {
        let dir = checkout(&[
            (
                "source/guide/filters.md",
                "---\ntitle: Filters\n---\n\n## Filter Arguments\n\nSome filters can take arguments, separated by spaces from the filter name and each other.",
            ),
            (
                "source/api/index.md",
                "---\ntitle: API\n---\n\n## Vue.extend\n\nCreate a subclass of the base Vue constructor, which can be instantiated with new.",
            ),
        ]);
        let pages = load_pages(dir.path(), &versions()[0]).unwrap();
        assert_eq!(url_paths(&pages), ["api/", "guide/filters.html"]);
        assert_eq!(outline(&pages[1]), [("Filters", "Filter Arguments", Some("Filter-Arguments"))]);
    }

    #[test]
    fn maps_vue_1_files_to_their_routes_with_hexo_anchors() {
        let dir = checkout(&[
            (
                "src/guide/computed.md",
                "---\ntitle: Computed Properties\n---\n\n## Computed Setter\n\nComputed properties are by default getter-only, but you can also provide a setter when you need it.",
            ),
            (
                "src/api/index.md",
                "---\ntitle: API\n---\n\n## Vue.extend( options )\n\nCreate a subclass of the base Vue constructor. The argument should be an object containing component options.",
            ),
        ]);
        let pages = load_pages(dir.path(), &versions()[3]).unwrap();
        assert_eq!(url_paths(&pages), ["api/", "guide/computed.html"]);
        assert_eq!(outline(&pages[1]), [("Computed Properties", "Computed Setter", Some("Computed-Setter"))]);
    }
}
