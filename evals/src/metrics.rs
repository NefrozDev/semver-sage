use semver_sage_core::{Framework, types::Citation};
use serde::{Deserialize, Serialize};

/// Explicit scope, as the UI pickers or a package.json would send it.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Scope {
    pub framework: Option<Framework>,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GoldenItem {
    pub id: String,
    pub question: String,
    #[serde(default)]
    pub request: Scope,
    /// The indexed docs version the answer must come from.
    pub framework: Framework,
    pub version: String,
    /// URL fragments of relevant docs (page path, optionally with #anchor).
    pub expect: Vec<String>,
}

/// One question's scores, or their mean over `count` questions.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Scores {
    pub count: usize,
    pub hit1: f64,
    pub hit5: f64,
    pub recall5: f64,
    pub reciprocal_rank: f64,
    pub version_precision5: f64,
}

#[allow(clippy::cast_precision_loss)]
fn ratio(part: usize, whole: usize) -> f64 {
    if whole == 0 { 0.0 } else { part as f64 / whole as f64 }
}

fn same_version(item: &GoldenItem, found: &Citation) -> bool {
    found.framework == item.framework && found.version == item.version
}

/// Relevant = right framework and version, and the URL matches an expected page or anchor.
fn is_relevant(item: &GoldenItem, found: &Citation) -> bool {
    same_version(item, found) && item.expect.iter().any(|fragment| found.url.contains(fragment))
}

pub fn score_item(item: &GoldenItem, results: &[Citation]) -> Scores {
    let top5 = &results[..results.len().min(5)];
    let rank = results.iter().position(|found| is_relevant(item, found));
    let within = |max: usize| f64::from(u8::from(rank.is_some_and(|rank| rank < max)));
    let found = item
        .expect
        .iter()
        .filter(|fragment| top5.iter().any(|found| same_version(item, found) && found.url.contains(fragment.as_str())));
    Scores {
        count: 1,
        hit1: within(1),
        hit5: within(5),
        recall5: ratio(found.count(), item.expect.len()),
        reciprocal_rank: rank.map_or(0.0, |rank| ratio(1, rank + 1)),
        version_precision5: ratio(top5.iter().filter(|found| same_version(item, found)).count(), top5.len()),
    }
}

pub fn summarize<'a>(scores: impl Iterator<Item = &'a Scores> + Clone) -> Scores {
    let count = scores.clone().count();
    let mean = |metric: fn(&Scores) -> f64| scores.clone().map(metric).sum::<f64>() * ratio(1, count);
    Scores {
        count,
        hit1: mean(|s| s.hit1),
        hit5: mean(|s| s.hit5),
        recall5: mean(|s| s.recall5),
        reciprocal_rank: mean(|s| s.reciprocal_rank),
        version_precision5: mean(|s| s.version_precision5),
    }
}

/// "Tuning" questions were used to calibrate the search; "holdout" ones were not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Set {
    Tuning,
    Holdout,
}

/// A "since when?" question and the oldest indexed version whose docs cover its subject.
#[derive(Debug, Clone, Deserialize)]
pub struct SinceItem {
    pub id: String,
    pub question: String,
    pub framework: Framework,
    pub earliest: String,
    pub set: Set,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SinceScore {
    /// The question is recognized as a "since when?" question.
    pub detected: bool,
    /// The search names the expected version as the earliest.
    pub correct: bool,
    /// A source from the expected version is among the citations.
    pub cited: bool,
}

pub fn score_since(item: &SinceItem, detected: bool, earliest: Option<&str>, cited: &[&str]) -> SinceScore {
    let expected = item.earliest.as_str();
    SinceScore { detected, correct: earliest == Some(expected), cited: cited.contains(&expected) }
}

#[derive(Debug, PartialEq)]
pub struct SinceSummary {
    pub count: usize,
    pub detection: f64,
    pub accuracy: f64,
    pub cited: f64,
}

pub fn summarize_since(scores: impl Iterator<Item = SinceScore> + Clone) -> SinceSummary {
    let count = scores.clone().count();
    let rate = |is: fn(&SinceScore) -> bool| ratio(scores.clone().filter(is).count(), count);
    SinceSummary { count, detection: rate(|s| s.detected), accuracy: rate(|s| s.correct), cited: rate(|s| s.cited) }
}

/// Whether an answer cites one of its sources with a marker like [2], and how many markers point at
/// a source that doesn't exist.
pub fn citation_stats(answer: &str, sources: usize) -> (bool, usize) {
    let markers = answer.split('[').skip(1).filter_map(|rest| {
        let number = &rest[..rest.find(']')?];
        let is_marker = (1..=2).contains(&number.len()) && number.bytes().all(|b| b.is_ascii_digit());
        number.parse::<usize>().ok().filter(|_| is_marker)
    });
    let (valid, invalid): (Vec<usize>, Vec<usize>) = markers.partition(|n| (1..=sources).contains(n));
    (!valid.is_empty(), invalid.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item() -> GoldenItem {
        GoldenItem {
            id: "x".into(),
            question: "q".into(),
            request: Scope::default(),
            framework: Framework::Vue,
            version: "2".into(),
            expect: vec!["v2/guide/filters.html".into(), "v2/api/#Vue-filter".into()],
        }
    }

    fn found(version: &str, url: &str) -> Citation {
        Citation {
            n: 1,
            framework: Framework::Vue,
            version: version.into(),
            first_version: version.into(),
            last_version: version.into(),
            url: url.into(),
            page_title: String::new(),
            section: String::new(),
            snippet: String::new(),
        }
    }

    #[test]
    fn scores_rank_based_metrics_on_the_first_relevant_result() {
        let results = [
            found("2", "https://v2.vuejs.org/v2/guide/computed.html"),
            found("2", "https://v2.vuejs.org/v2/guide/filters.html#Basics"),
        ];
        let expected =
            Scores { count: 1, hit1: 0.0, hit5: 1.0, recall5: 0.5, reciprocal_rank: 0.5, version_precision5: 1.0 };
        assert_eq!(score_item(&item(), &results), expected);
    }

    #[test]
    fn does_not_count_the_right_page_from_the_wrong_version() {
        let score = score_item(&item(), &[found("3", "https://v2.vuejs.org/v2/guide/filters.html")]);
        assert_eq!(score, Scores { count: 1, ..Scores::default() });
    }

    #[test]
    fn counts_a_hit_after_the_top_5_in_the_mean_rank_only() {
        let mut results = vec![found("2", "a"); 5];
        results.push(found("2", "v2/guide/filters.html"));
        let score = score_item(&item(), &results);
        assert_eq!((score.hit5, score.recall5, score.reciprocal_rank), (0.0, 0.0, 1.0 / 6.0));
    }

    #[test]
    fn measures_how_many_of_the_top_5_come_from_the_asked_version() {
        let results = [found("2", "a"), found("3", "b"), found("2", "c"), found("3", "d")];
        assert_eq!(score_item(&item(), &results).version_precision5, 0.5);
    }

    #[test]
    fn averages_item_scores() {
        let scores = [score_item(&item(), &[found("2", "v2/api/#Vue-filter")]), score_item(&item(), &[])];
        let summary = summarize(scores.iter());
        assert_eq!((summary.count, summary.hit1, summary.reciprocal_rank), (2, 0.5, 0.5));
        assert_eq!(summarize([].iter()), Scores::default());
    }

    #[test]
    fn finds_valid_and_dangling_markers() {
        assert_eq!(citation_stats("Use Vue.filter [1][7].", 6), (true, 1));
        assert_eq!(citation_stats("Not markers: [a], [123], [], [", 6), (false, 0));
        assert_eq!(citation_stats("No sources here.", 6), (false, 0));
    }

    #[test]
    fn is_correct_only_when_the_search_names_the_expected_version() {
        let item = SinceItem {
            id: "s".into(),
            question: "When was useId added?".into(),
            framework: Framework::React,
            earliest: "18".into(),
            set: Set::Holdout,
        };
        let score = |detected, correct, cited| SinceScore { detected, correct, cited };
        assert_eq!(score_since(&item, true, Some("18"), &["18", "19"]), score(true, true, true));
        assert_eq!(score_since(&item, true, Some("16.6"), &["16.6", "18"]), score(true, false, true));
        assert_eq!(score_since(&item, false, None, &[]), score(false, false, false));
    }

    #[test]
    fn averages_detection_accuracy_and_citation_rates() {
        let score = |detected, correct, cited| SinceScore { detected, correct, cited };
        let scores =
            [score(true, true, true), score(true, false, true), score(false, false, false), score(true, true, false)];
        let expected = SinceSummary { count: 4, detection: 0.75, accuracy: 0.5, cited: 0.5 };
        assert_eq!(summarize_since(scores.into_iter()), expected);
        let none = SinceSummary { count: 0, detection: 0.0, accuracy: 0.0, cited: 0.0 };
        assert_eq!(summarize_since([].into_iter()), none);
    }
}
