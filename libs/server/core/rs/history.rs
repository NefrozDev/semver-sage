//! "Since when?" questions: find the oldest indexed version whose docs cover a subject.
//!
//! Similarity alone can't decide it: old pages that merely look alike (React 0.13's add-ons page
//! for "portals") score close to the real thing. So a hit only counts as evidence when it is close
//! to the best hit AND mentions the subject literally ("portal", "useId", "app router").

use std::{collections::HashSet, sync::LazyLock};

use fancy_regex::Regex;

use crate::js::{JsRegex, escape_regex, is_js_space, js_regex, utf16_len};

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct HistoryHit {
    pub id: i64,
    /// Cosine similarity to the question (1 = identical).
    pub sim: f64,
    pub first_version_num: i32,
    pub last_version_num: i32,
    pub url_path: String,
    pub source_path: String,
    pub page_title: String,
    pub section: String,
    pub anchor: Option<String>,
    pub content: String,
}

/// How far below the best hit a hit may score and still count. Calibrated on evals/golden-since.
pub const SIMILARITY_MARGIN: f64 = 0.07;
/// Sources given to the LLM: the oldest evidence first, then the closest hits.
pub const HISTORY_TOP_K: usize = 6;
const OLDEST_SOURCES: usize = 2;
const MAX_SUBJECT_WORDS: usize = 4;

/// Too generic to require literally: "built-in fetch" must match "fetch", not "built-in".
const GENERIC_WORDS: &str = " built-in builtin native new feature features api apis function functions method \
methods option options flag flags module modules keyword operator block directive directives syntax type types \
component components decorator decorators property properties class classes support way ability ";

const WORD_START: &str = r"(?<![\w$])";
const WORD_END: &str = r"(?![\w$])";
const WORD_SEPARATOR: &str = r"[\s_-]{1,3}";

static SNAKE_OR_KEBAB: LazyLock<Regex> = LazyLock::new(|| js_regex(r"^[a-z]+(?:[_-][a-z]+)+$", "i"));

/// camelCase, snake_case, dotted, @-prefixed...: matched exactly, not stemmed.
fn is_identifier(word: &str) -> bool {
    word.chars().any(|c| !c.is_ascii_alphabetic() && c != '-')
        || word.as_bytes().windows(2).any(|w| w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase())
}

/// Light stemming: "interceptors" matches "interceptor", "signals" matches "signaling".
fn stem(word: &str) -> &str {
    let mut ending = word.chars().rev();
    match (ending.next(), ending.next()) {
        (Some('s' | 'S'), Some(before)) if utf16_len(word) > 3 && !matches!(before, 's' | 'S') => {
            &word[..word.len() - 1]
        }
        _ => word,
    }
}

fn word_pattern(word: &str) -> String {
    if SNAKE_OR_KEBAB.test(word) {
        // "worker_threads" is titled "Worker threads".
        return word.split(['_', '-']).map(escape_regex).collect::<Vec<_>>().join(WORD_SEPARATOR) + WORD_END;
    }
    if is_identifier(word) {
        return escape_regex(word) + WORD_END;
    }
    escape_regex(stem(word)) + r"\w{0,3}" + WORD_END
}

fn subject_words(topic: &str) -> Vec<String> {
    topic
        .split(is_js_space)
        .map(|word| word.replace(['"', '\'', '`'], ""))
        .map(|word| word.strip_suffix("()").map(str::to_owned).unwrap_or(word))
        .filter(|word| !word.is_empty() && !GENERIC_WORDS.contains(&format!(" {} ", word.to_lowercase())))
        .take(MAX_SUBJECT_WORDS)
        .collect()
}

/// The subject as a phrase to find in a chunk: "app router" must appear as such (Next.js 9 docs
/// mention "app" and "router" separately). `None` when only generic words are left.
pub fn subject_pattern(topic: &str) -> Option<Regex> {
    let words = subject_words(topic);
    if words.is_empty() {
        return None;
    }
    let phrase = words
        .iter()
        .map(|w| word_pattern(w.strip_suffix("()").unwrap_or(w)))
        .collect::<Vec<_>>()
        .join(WORD_SEPARATOR);
    Some(js_regex(&format!("{WORD_START}{phrase}"), "i"))
}

/// The words of a subject, for a cheap SQL prefilter (`ILIKE ALL`) before `subject_pattern`.
pub fn subject_like_patterns(topic: &str) -> Vec<String> {
    subject_words(topic)
        .iter()
        .flat_map(|word| word.split(['_', '-']))
        .map(|word| if is_identifier(word) { word } else { stem(word) })
        .filter(|word| !word.is_empty())
        .map(|word| format!("%{}%", word.replace('\\', r"\\").replace('%', r"\%").replace('_', r"\_")))
        .collect()
}

/// True when every word of the subject is an API name ("getServerSideProps", "fs.promises"): such a
/// name in a title is evidence anywhere in the docs, even on pages unlike today's (Next.js 9
/// documents getServerSideProps on its data fetching page).
pub fn is_api_name(topic: &str) -> bool {
    let words = subject_words(topic);
    // Not snake_case: "worker_threads" also matches "worker threads" in prose (Node 4's addons page).
    !words.is_empty() && words.iter().all(|w| is_identifier(w) && !SNAKE_OR_KEBAB.test(w))
}

/// How a hit refers to the subject. A page or section about it ("fetch", "Portals") is stronger
/// than a passing mention: Angular 10's roadmap mentions standalone components four majors early.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceLevel {
    Title,
    Text,
    Similar,
}

pub fn is_evidence(hit: &HistoryHit, subject: Option<&Regex>, level: EvidenceLevel) -> bool {
    let Some(subject) = subject else { return true };
    match level {
        EvidenceLevel::Similar => true,
        EvidenceLevel::Title => subject.test(&format!("{}\n{}", hit.page_title, hit.section)),
        EvidenceLevel::Text => subject.test(&format!("{}\n{}\n{}", hit.page_title, hit.section, hit.content)),
    }
}

/// Hits that are evidence for the subject: close to the best hit and, when the subject has a
/// specific word, naming it in a title, or else in the text. Falls back to the closest hits.
pub fn relevant_hits(candidates: &[HistoryHit], subject: Option<&Regex>) -> (Vec<HistoryHit>, EvidenceLevel) {
    let best = candidates.iter().map(|c| c.sim).fold(f64::NEG_INFINITY, f64::max);
    let mut close: Vec<HistoryHit> =
        candidates.iter().filter(|c| c.sim >= best - SIMILARITY_MARGIN).cloned().collect();
    close.sort_by(|a, b| b.sim.total_cmp(&a.sim));
    if subject.is_some() {
        for level in [EvidenceLevel::Title, EvidenceLevel::Text] {
            let hits: Vec<HistoryHit> = close.iter().filter(|c| is_evidence(c, subject, level)).cloned().collect();
            if !hits.is_empty() {
                return (hits, level);
            }
        }
    }
    close.truncate(HISTORY_TOP_K);
    (close, EvidenceLevel::Similar)
}

#[derive(Debug, Clone, PartialEq)]
pub struct HistoryPick {
    pub hit: HistoryHit,
    /// The version to cite the hit at.
    pub cite_num: i32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HistorySelection {
    /// Oldest version (as a number) with evidence, or `None` when nothing was found.
    pub earliest_num: Option<i32>,
    /// Hits to cite, oldest first.
    pub picks: Vec<HistoryPick>,
}

/// Picks the sources for the answer: the oldest evidence (cited at the version it first appears
/// in), then the closest hits (cited at their newest version up to `up_to_num`), in version order.
/// `older` are hits on the same pages found by the literal search, older than any vector hit.
pub fn select_history(relevant: &[HistoryHit], older: &[HistoryHit], up_to_num: i32) -> HistorySelection {
    let mut seen = HashSet::new();
    let evidence: Vec<&HistoryHit> = older.iter().chain(relevant).filter(|h| seen.insert(h.id)).collect();
    let mut by_age = evidence.clone();
    by_age.sort_by(|a, b| a.first_version_num.cmp(&b.first_version_num).then(b.sim.total_cmp(&a.sim)));
    let mut by_similarity = evidence;
    by_similarity.sort_by(|a, b| b.sim.total_cmp(&a.sim));

    let mut picks: Vec<HistoryPick> = Vec::new();
    // A long section is split into several chunks: cite each version's section once.
    let mut cited = HashSet::new();
    let mut take = |hits: &[&HistoryHit], limit: usize, cite_at: &dyn Fn(&HistoryHit) -> i32| {
        for hit in hits {
            if picks.len() >= limit {
                break;
            }
            let cite_num = cite_at(hit);
            let key = (cite_num, hit.url_path.clone(), hit.section.clone());
            if picks.iter().any(|p| p.hit.id == hit.id) || !cited.insert(key) {
                continue;
            }
            picks.push(HistoryPick { hit: (*hit).clone(), cite_num });
        }
    };
    take(&by_age, OLDEST_SOURCES, &|hit| hit.first_version_num);
    take(&by_similarity, HISTORY_TOP_K, &|hit| hit.last_version_num.min(up_to_num));
    picks.sort_by_key(|p| p.cite_num);
    HistorySelection { earliest_num: by_age.first().map(|h| h.first_version_num), picks }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(id: i64, sim: f64, section: &str) -> HistoryHit {
        HistoryHit {
            id,
            sim,
            first_version_num: 16_000_000,
            last_version_num: 16_000_000,
            url_path: "docs/page.html".into(),
            source_path: "docs/page.md".into(),
            page_title: "Page".into(),
            section: section.into(),
            anchor: None,
            content: "Text.".into(),
        }
    }

    fn versions(hit: HistoryHit, first: i32, last: i32) -> HistoryHit {
        HistoryHit { first_version_num: first * 1_000_000, last_version_num: last * 1_000_000, ..hit }
    }

    fn content(hit: HistoryHit, content: &str) -> HistoryHit {
        HistoryHit { content: content.into(), ..hit }
    }

    #[test]
    fn finds_the_subject_as_a_phrase() {
        for (topic, text, expected) in [
            ("portals", "Portals", true),
            ("interceptors", "Binding interceptor classes", true),
            ("signals", "Signaling", true),
            ("useId", "useId()", true),
            ("useId", "useIdentity", false),
            ("React.memo", "Use React.memo to skip renders", true),
            ("express.json()", "express.json([options])", true),
            ("@defer block", "Use @defer to load", true),
            ("App Router", "The app router uses layouts", true),
            ("App Router", "Use next/router in your _app", false),
            ("worker_threads", "Worker threads", true),
            ("optional chaining", "Optional-chaining operator", true),
            // Generic words are dropped: "built-in fetch" looks for "fetch".
            ("built-in fetch", "The fetch() function", true),
            // Regex characters from the question are plain text.
            ("a+b (c)", "a+b (c)", true),
        ] {
            assert_eq!(subject_pattern(topic).unwrap().test(text), expected, "{topic} in {text}");
        }
        assert!(subject_pattern("new built-in API").is_none());
    }

    #[test]
    fn like_patterns_are_stemmed_split_and_escaped() {
        assert_eq!(subject_like_patterns("interceptors"), ["%interceptor%"]);
        assert_eq!(subject_like_patterns("useId"), ["%useId%"]);
        assert_eq!(subject_like_patterns("worker_threads"), ["%worker%", "%thread%"]);
        assert_eq!(subject_like_patterns("100% done"), [r"%100\%%", "%done%"]);
        assert_eq!(subject_like_patterns("built-in API"), Vec::<String>::new());
    }

    #[test]
    fn tells_api_names_from_prose() {
        for (topic, expected) in [
            ("getServerSideProps", true),
            ("fs.promises", true),
            ("next/image", true),
            ("@defer block", true),
            ("worker_threads", false),
            ("interceptors", false),
            ("App Router", false),
            ("new API", false),
        ] {
            assert_eq!(is_api_name(topic), expected, "{topic}");
        }
    }

    #[test]
    fn requires_the_subject_in_a_title_or_anywhere_depending_on_the_level() {
        let subject = subject_pattern("portals");
        let in_title = content(hit(1, 0.8, "Portals"), "Render children elsewhere.");
        let in_text = content(hit(2, 0.8, "Overview"), "See portals.");
        assert!(is_evidence(&in_title, subject.as_ref(), EvidenceLevel::Title));
        assert!(!is_evidence(&in_text, subject.as_ref(), EvidenceLevel::Title));
        assert!(is_evidence(&in_text, subject.as_ref(), EvidenceLevel::Text));
        assert!(is_evidence(&hit(3, 0.8, "Other"), subject.as_ref(), EvidenceLevel::Similar));
        assert!(is_evidence(&hit(3, 0.8, "Other"), None, EvidenceLevel::Title));
    }

    #[test]
    fn keeps_close_hits_naming_the_subject_so_lookalikes_do_not_count() {
        let best = hit(1, 0.85, "Portals");
        let lookalike = content(hit(2, 0.83, "Add-ons"), "Videos about React.");
        let passing = content(hit(3, 0.84, "Overview"), "Portals are coming.");
        let too_far = hit(4, 0.85 - SIMILARITY_MARGIN - 0.01, "Portals");
        let portals = subject_pattern("portals");

        let all = [lookalike.clone(), best.clone(), passing.clone(), too_far];
        assert_eq!(relevant_hits(&all, portals.as_ref()), (vec![best], EvidenceLevel::Title));
        assert_eq!(
            relevant_hits(&[passing.clone(), lookalike.clone()], portals.as_ref()),
            (vec![passing.clone()], EvidenceLevel::Text)
        );
        assert_eq!(
            relevant_hits(&[lookalike.clone(), passing.clone()], subject_pattern("suspense").as_ref()),
            (vec![passing, lookalike], EvidenceLevel::Similar)
        );
        assert_eq!(relevant_hits(&[], portals.as_ref()), (vec![], EvidenceLevel::Similar));
    }

    fn picked(selection: &HistorySelection) -> Vec<(i64, i32)> {
        selection.picks.iter().map(|p| (p.hit.id, p.cite_num / 1_000_000)).collect()
    }

    #[test]
    fn cites_the_oldest_evidence_at_its_first_version_and_the_others_at_their_newest() {
        let old = versions(hit(1, 0.7, "Section"), 6, 11);
        let older = versions(hit(2, 0.6, "Section"), 4, 5);
        let mut relevant: Vec<HistoryHit> = [0.9, 0.88, 0.86, 0.84, 0.82]
            .iter()
            .zip(10..)
            .map(|(sim, id)| versions(hit(id, *sim, &format!("Section {sim}")), 12, 14))
            .collect();
        relevant.push(old.clone());

        let selection = select_history(&relevant, &[older], 13_000_000);
        assert_eq!(selection.earliest_num, Some(4_000_000));
        // Capped at the asked version (13), oldest first, at most 6 sources.
        assert_eq!(picked(&selection), [(2, 4), (1, 6), (10, 13), (11, 13), (12, 13), (13, 13)]);

        // The same chunk found by both searches is cited once.
        let twice = select_history(&[old.clone(), relevant[0].clone()], &[old], 14_000_000);
        assert_eq!(picked(&twice), [(1, 6), (10, 12)]);
    }

    #[test]
    fn cites_a_section_split_into_several_chunks_once_per_version() {
        let hits = [
            versions(hit(1, 0.95, "Interceptors"), 12, 12),
            versions(hit(2, 0.9, "Interceptors"), 4, 4),
            versions(hit(3, 0.89, "Interceptors"), 4, 4),
            versions(hit(4, 0.7, "Basics"), 4, 4),
        ];
        assert_eq!(picked(&select_history(&hits, &[], 12_000_000)), [(2, 4), (4, 4), (1, 12)]);
    }

    #[test]
    fn finds_nothing_without_evidence() {
        let nothing = HistorySelection { earliest_num: None, picks: vec![] };
        assert_eq!(select_history(&[], &[], 14_000_000), nothing);
    }
}
