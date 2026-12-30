use semver_sage_core::{
    js::{JsRegex, collapse_spaces, group, is_js_space, trim, trim_end, utf16_len},
    re,
};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageChunk {
    pub page_title: String,
    /// Heading trail inside the page ("Computed Properties > Basic Example"); page title if none.
    pub section: String,
    pub anchor: Option<String>,
    pub text: String,
}

/// Turns a heading (and the headings it sits under) into the anchor id the docs site generates.
pub type Slugify<'a> = &'a dyn Fn(&str, &[String]) -> String;

pub struct ChunkOptions<'a> {
    pub slugify: Slugify<'a>,
    /// Soft cap per chunk; sections above it are split on paragraph boundaries.
    pub max_chars: usize,
    /// Chunks with fewer meaningful characters are dropped.
    pub min_chars: usize,
    /// Deepest heading level that starts a new chunk.
    pub split_depth: usize,
}

impl<'a> ChunkOptions<'a> {
    pub fn new(slugify: Slugify<'a>) -> Self {
        Self { slugify, max_chars: 1500, min_chars: 60, split_depth: 3 }
    }
}

fn is_fence(line: &str) -> bool {
    let line = line.trim_start_matches(is_js_space);
    line.starts_with("```") || line.starts_with("~~~")
}

fn is_id(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Heading text without its closing sequence ("Usage ##" -> "Usage"); keeps at least one char.
fn heading_text(raw: &str) -> &str {
    let text = trim_end(raw);
    let kept = text.trim_end_matches('#');
    trim_end(if kept.is_empty() { &text[..text.len().min(1)] } else { kept })
}

/// "Intro {#intro}" -> ("Intro", Some("intro")); no valid trailing id -> the text as it was.
fn split_custom_id(raw: &str) -> (&str, Option<&str>) {
    let text = trim_end(raw);
    text.strip_suffix('}')
        .and_then(|inside| inside.rsplit_once("{#"))
        .filter(|(_, id)| is_id(id))
        .map_or((raw, None), |(heading, id)| (heading, Some(id)))
}

/// react.dev heading ids: "## Usage {/*usage*/}" -> "## Usage {#usage}".
fn mdx_heading_id(line: &str) -> Option<String> {
    if !re!(r"^#{1,6}\s").test(line) {
        return None;
    }
    let (heading, id) = trim_end(line).strip_suffix("*/}")?.rsplit_once("{/*")?;
    let id = trim(id);
    is_id(id).then(|| format!("{} {{#{id}}}", trim_end(heading)))
}

/// Applies `mdx_heading_id` to every line and drops the blank lines right after a converted heading:
/// blank lines decide where chunks split.
fn mdx_heading_ids(text: &str) -> String {
    let mut out = Vec::new();
    let mut after_id = false;
    for line in text.split('\n') {
        if after_id && trim(line).is_empty() {
            continue;
        }
        let converted = mdx_heading_id(line);
        after_id = converted.is_some();
        out.push(converted.unwrap_or_else(|| line.to_owned()));
    }
    out.join("\n")
}

/// Drops HTML tags, except in `code spans`.
fn strip_html(line: &str) -> String {
    let strip = |prose: &str| re!(r"<\/?[A-Za-z][^>]*>").remove_all(prose);
    let mut out = String::with_capacity(line.len());
    let mut end = 0;
    for code in re!(r"`+[^`]*`+").find_iter(line).map_while(Result::ok) {
        out.push_str(&strip(&line[end..code.start()]));
        out.push_str(code.as_str());
        end = code.end();
    }
    out.push_str(&strip(&line[end..]));
    out
}

pub fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
}

/// Normalizes docs markdown from different site generators (VitePress, Hexo, ...) into plain
/// markdown: drops frontmatter, scripts/styles and HTML tags, keeps code blocks intact.
/// Returns the frontmatter title and the body.
pub fn clean_markdown(markdown: &str) -> (Option<String>, String) {
    let mut text = markdown.replace("\r\n", "\n").replace('\r', "\n");
    let mut title = None;

    if let Some(frontmatter) = re!(r"^---\n([\s\S]*?)\n---\n").exec(&text) {
        if let Some(value) = re!(r"^title:(.*)$", "m").exec(group(&frontmatter, 1)) {
            title = Some(unquote(trim(group(&value, 1))).to_owned()).filter(|t| !t.is_empty());
        }
        let length = group(&frontmatter, 0).len();
        text = text.split_off(length);
    }

    // Hexo tags (Vue 2 docs)
    text = re!(r"\{%\s*codeblock\s+lang:(\w+)\s*%\}").replace_all_with(&text, |c| format!("```{}", group(c, 1)));
    text = re!(r"\{%\s*endcodeblock\s*%\}").replace_all_with(&text, |_| "```".to_owned());
    text = re!(r"\{%\s*(end)?raw\s*%\}").remove_all(&text);
    text = re!(r"<!--[\s\S]*?-->").remove_all(&text);
    // MDX heading ids (react.dev) become "{#usage}" before MDX comments (Next.js docs) go
    text = re!(r"\{\/\*[\s\S]*?\*\/\}").remove_all(&mdx_heading_ids(&text));

    let mut out: Vec<String> = Vec::new();
    let mut in_fence = false;
    let mut skip_until: Option<String> = None;

    for line in text.split('\n') {
        if let Some(close) = &skip_until {
            if line.to_ascii_lowercase().contains(close) {
                skip_until = None;
            }
            continue;
        }
        if is_fence(line) {
            in_fence = !in_fence;
            out.push(line.to_owned());
            continue;
        }
        if in_fence {
            out.push(line.to_owned());
            continue;
        }

        let trimmed = trim(line);
        if let Some(block) = re!(r"^<(script|style)\b", "i").exec(trimmed) {
            let close = format!("</{}>", group(&block, 1).to_ascii_lowercase());
            if !trimmed.to_ascii_lowercase().contains(&close) {
                skip_until = Some(close);
            }
        // VitePress API-style toggles carry meaning: keep them as labels.
        } else if trimmed.starts_with(r#"<div class="options-api">"#) {
            out.push("*(Options API)*".to_owned());
        } else if trimmed.starts_with(r#"<div class="composition-api">"#) {
            out.push("*(Composition API)*".to_owned());
        } else if trimmed.starts_with(":::") {
            out.extend(container_label(trimmed));
        } else {
            out.push(strip_html(line));
        }
    }

    let body = re!(r"\n{3,}").replace_all_with(&out.join("\n"), |_| "\n\n".to_owned());
    (title, trim(&body).to_owned())
}

/// Drops one optional quote on each side, never leaving nothing behind.
fn unquote(value: &str) -> &str {
    let value = if value.len() > 1 { value.strip_prefix(['\'', '"']).unwrap_or(value) } else { value };
    if value.len() > 1 { value.strip_suffix(['\'', '"']).unwrap_or(value) } else { value }
}

/// VitePress containers: "::: tip Note" -> "**Note**"; the closing ":::" has no label.
fn container_label(line: &str) -> Option<String> {
    let rest = trim(line.trim_start_matches(':'));
    let kind = re!(r"^\w[\w-]*").find(rest).ok()??.as_str();
    if kind == "code-group" {
        return None;
    }
    let label = trim(&rest[kind.len()..]);
    Some(format!("**{}**", if label.is_empty() { capitalize(kind) } else { label.to_owned() }))
}

/// A heading's plain text and its custom id, if it has one.
fn clean_heading(raw: &str) -> (String, Option<String>) {
    let (without_id, custom_id) = split_custom_id(raw);
    let text = re!(r"\[([^[\]]+)\]\([^()]*\)").replace_all_with(&strip_html(without_id), |c| group(c, 1).to_owned());
    (trim(&collapse_spaces(&text.replace('`', ""))).to_owned(), custom_id.map(str::to_owned))
}

/// Splits text into blocks at blank lines, never inside a fenced code block.
fn blocks(text: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    let mut in_fence = false;
    for line in text.split('\n') {
        if is_fence(line) {
            in_fence = !in_fence;
        }
        if in_fence || !trim(line).is_empty() {
            current.push(line);
        } else if !current.is_empty() {
            result.push(current.join("\n"));
            current.clear();
        }
    }
    if !current.is_empty() {
        result.push(current.join("\n"));
    }
    result
}

fn pack(text: &str, max_chars: usize) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    for block in blocks(text) {
        if current.is_empty() {
            current = block;
        } else if utf16_len(&current) + utf16_len(&block) + 2 > max_chars {
            parts.push(std::mem::replace(&mut current, block));
        } else {
            current.push_str("\n\n");
            current.push_str(&block);
        }
    }
    if !current.is_empty() {
        parts.push(current);
    }
    parts
}

fn meaningful_chars(text: &str) -> usize {
    text.chars().filter(|c| !is_js_space(*c) && !"*_`#>|-".contains(*c)).map(char::len_utf16).sum()
}

struct Section<'a> {
    trail: String,
    anchor: Option<String>,
    lines: Vec<&'a str>,
}

/// Splits a docs page into heading-scoped chunks (h2..h`split_depth`; deeper headings stay in the text).
pub fn chunk_markdown(markdown: &str, options: &ChunkOptions) -> Vec<PageChunk> {
    let (mut page_title, body) = clean_markdown(markdown);

    let mut section = Section { trail: String::new(), anchor: None, lines: Vec::new() };
    let mut sections = Vec::new();
    // Open headings by level: stack[0] is the current h2 ("" when the page skipped it), stack[1] the
    // h3 under it, ...
    let mut stack: Vec<String> = Vec::new();
    let mut in_fence = false;

    for line in body.split('\n') {
        if is_fence(line) {
            in_fence = !in_fence;
        }
        let heading = if in_fence { None } else { re!(r"^(#{1,6})\s+(\S.*)$").exec(line) };
        let Some(heading) = heading.filter(|h| group(h, 1).len() <= options.split_depth) else {
            section.lines.push(line);
            continue;
        };
        let level = group(&heading, 1).len();
        let (text, custom_id) = clean_heading(heading_text(group(&heading, 2)));
        if level == 1 {
            page_title.get_or_insert(text);
            continue;
        }
        stack.resize(level - 2, String::new());
        let open = |stack: &[String]| stack.iter().filter(|h| !h.is_empty()).cloned().collect::<Vec<_>>();
        let anchor = custom_id.unwrap_or_else(|| (options.slugify)(&text, &open(&stack)));
        stack.push(text);
        let next = Section { trail: open(&stack).join(" > "), anchor: Some(anchor), lines: Vec::new() };
        sections.push(std::mem::replace(&mut section, next));
    }
    sections.push(section);

    let title = page_title.unwrap_or_else(|| "Untitled".to_owned());
    let mut chunks = Vec::new();
    for Section { trail, anchor, lines } in sections {
        for text in pack(trim(&lines.join("\n")), options.max_chars) {
            if meaningful_chars(&text) >= options.min_chars {
                let section = if trail.is_empty() { title.clone() } else { trail.clone() };
                chunks.push(PageChunk { page_title: title.clone(), section, anchor: anchor.clone(), text });
            }
        }
    }
    chunks
}

/// Stable identity of a chunk's content at a URL; unchanged chunks hash the same across versions.
pub fn chunk_hash(url_path: &str, chunk: &PageChunk) -> String {
    let normalized = format!("{url_path}\n{}\n{}", chunk.section, trim(&collapse_spaces(&chunk.text)));
    Sha256::digest(normalized).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// VitePress-style anchors: "Basic Example" -> "basic-example".
pub fn kebab_slug(heading: &str) -> String {
    hexo_slug(&heading.to_lowercase())
}

/// GitHub / github-slugger anchors: "req.params" -> "reqparams", "Foo Bar" -> "foo-bar".
pub fn github_slug(heading: &str) -> String {
    let kept = re!(r"[^\p{L}\p{N}\s_-]").remove_all(&heading.to_lowercase());
    trim(&kept).chars().map(|c| if is_js_space(c) { '-' } else { c }).collect()
}

/// Hexo-style anchors (case kept): "Vue.extend( options )" -> "Vue-extend-options".
pub fn hexo_slug(heading: &str) -> String {
    re!(r"[^\p{L}\p{N}]+").replace_all_with(heading, |_| "-".to_owned()).trim_matches('-').to_owned()
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn chunks(markdown: &str, adjust: impl Fn(&mut ChunkOptions)) -> Vec<PageChunk> {
        let slugify = |heading: &str, _: &[String]| kebab_slug(heading);
        let mut options = ChunkOptions::new(&slugify);
        adjust(&mut options);
        chunk_markdown(markdown, &options)
    }

    fn para(text: &str) -> String {
        [text; 20].join(" ")
    }

    fn outline(chunks: &[PageChunk]) -> Vec<(&str, Option<&str>)> {
        chunks.iter().map(|c| (c.section.as_str(), c.anchor.as_deref())).collect()
    }

    #[test]
    fn reads_the_title_and_drops_scripts_hexo_tags_and_html_outside_code() {
        let markdown = r#"---
title: Computed Properties and Watchers
type: guide
---
<script>
const x = '#Watchers'
</script>
<p class="tip">Use the `<template>` tag wisely.</p>
{% raw %}
```html
<div id="app">{{ msg }}</div>
```
{% endraw %}"#;
        let (title, body) = clean_markdown(markdown);
        assert_eq!(title.as_deref(), Some("Computed Properties and Watchers"));
        assert_eq!(body, "Use the `<template>` tag wisely.\n\n```html\n<div id=\"app\">{{ msg }}</div>\n```");
    }

    #[test]
    fn unquotes_titles() {
        let title = |value: &str| clean_markdown(&format!("---\ntitle: {value}\n---\nx")).0;
        assert_eq!(title("'Quoted'").as_deref(), Some("Quoted"));
        assert_eq!(title("\"é\"").as_deref(), Some("é"));
        assert_eq!(title("'").as_deref(), Some("'"));
        assert_eq!(title(""), None);
    }

    #[test]
    fn turns_vitepress_containers_and_api_toggles_into_labels() {
        let markdown = "::: warning Caution\nDo not mutate.\n:::\n<div class=\"composition-api\">\nref()\n</div>";
        assert_eq!(clean_markdown(markdown).1, "**Caution**\nDo not mutate.\n*(Composition API)*\nref()");
        assert_eq!(clean_markdown("::: tip\nx\n:::").1, "**Tip**\nx");
    }

    #[test]
    fn chunks_by_h2_and_h3_with_heading_trails_and_anchors() {
        let markdown = [
            "# Computed Properties {#computed-properties}",
            &para("intro text"),
            "## Basic Example {#basic-example}",
            &para("basic text"),
            "### Getter Only",
            &para("getter text"),
            "```js",
            "# not a heading",
            "```",
        ]
        .join("\n\n");
        let chunks = chunks(&markdown, |_| ());
        assert_eq!(
            outline(&chunks),
            [
                ("Computed Properties", None),
                ("Basic Example", Some("basic-example")),
                ("Basic Example > Getter Only", Some("getter-only")),
            ]
        );
        assert!(chunks.iter().all(|c| c.page_title == "Computed Properties"));
        assert!(chunks[2].text.contains("# not a heading"));
    }

    #[test]
    fn can_split_on_deeper_headings_keeping_the_full_trail() {
        let markdown =
            ["## Callback API", "### Class: Dir", "#### dir.read()", &para("reads"), "##### Deep", &para("more")]
                .join("\n\n");
        let chunks = chunks(&markdown, |o| o.split_depth = 4);
        assert_eq!(outline(&chunks), [("Callback API > Class: Dir > dir.read()", Some("dir-read"))]);
        assert!(chunks[0].text.contains("##### Deep"));
    }

    #[test]
    fn a_skipped_heading_level_leaves_no_gap_in_the_trail() {
        assert_eq!(outline(&chunks(&format!("### Alone\n\n{}", para("text")), |_| ())), [("Alone", Some("alone"))]);
    }

    #[test]
    fn splits_long_sections_on_paragraph_boundaries_without_breaking_code() {
        let code = "```js\nconst a = 1\n\nconst b = 2\n```";
        let markdown = ["## Long", &para("alpha"), code, &para("beta"), &para("gamma")].join("\n\n");
        let chunks = chunks(&markdown, |o| o.max_chars = 250);
        assert!(chunks.len() > 1);
        assert!(chunks.iter().any(|c| c.text.contains(code)));
    }

    #[test]
    fn drops_near_empty_sections() {
        assert_eq!(chunks("## Empty\n\n---\n\n## Also empty", |_| ()), []);
        assert_eq!(chunks("", |_| ()), []);
    }

    #[test]
    fn reads_headings_closing_hashes_custom_and_mdx_ids() {
        let text = "text ".repeat(20);
        let markdown = format!("## Usage ##\n\n{text}\n\n## Hooks {{/*hooks*/}}\n\n{text}\n\n### C# {{#csharp}}\n\n{text}");
        assert_eq!(
            outline(&chunks(&markdown, |_| ())),
            [("Usage", Some("usage")), ("Hooks", Some("hooks")), ("Hooks > C#", Some("csharp"))]
        );
    }

    #[test]
    fn anchors_match_what_each_docs_site_generates() {
        assert_eq!(github_slug("req.params"), "reqparams");
        assert_eq!(github_slug("Using `next.config.js`"), "using-nextconfigjs");
        assert_eq!(kebab_slug("Computed Caching vs. Methods"), "computed-caching-vs-methods");
        assert_eq!(kebab_slug("Été 日本"), "été-日本");
        assert_eq!(hexo_slug("vm.$watch( expOrFn, callback, [options] )"), "vm-watch-expOrFn-callback-options");
    }

    #[test]
    fn hashes_are_whitespace_insensitive_but_path_sensitive() {
        let chunk = |text: &str| PageChunk {
            page_title: "T".into(),
            section: "S".into(),
            anchor: None,
            text: text.into(),
        };
        assert_eq!(chunk_hash("x.html", &chunk("a  b\nc")), chunk_hash("x.html", &chunk("a b c")));
        assert_ne!(chunk_hash("x.html", &chunk("a")), chunk_hash("y.html", &chunk("a")));
        assert_eq!(chunk_hash("x.html", &chunk("a")).len(), 64);
    }

    #[test]
    fn long_runs_of_separators_stay_fast() {
        const RUN: usize = 50_000;
        let started = Instant::now();
        kebab_slug(&format!("{}a", "-".repeat(RUN)));
        hexo_slug(&format!("a{}!", " ".repeat(RUN)));
        let lines = [
            format!("## Title{}x", " ".repeat(RUN)),
            format!("## {}x", "#".repeat(RUN)),
            format!("## {}", "[".repeat(RUN)),
            format!("## a {{#{}", "a".repeat(RUN)),
            format!(":::{}x", " ".repeat(RUN)),
            format!("---\ntitle: {}x\n---", " ".repeat(RUN)),
        ];
        chunks(&lines.join("\n"), |_| ());
        assert!(started.elapsed().as_secs() < 2, "{:?}", started.elapsed());
    }
}
