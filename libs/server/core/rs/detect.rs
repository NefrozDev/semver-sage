//! What a question is about: frameworks, versions, comparisons and "since when?" subjects.
//! Mirrors `libs/shared/types/src/lib/detect.ts`, which the web app still uses.

use std::{collections::BTreeMap, sync::LazyLock};

use fancy_regex::Regex;

use crate::{
    Framework,
    js::{JsRegex, collapse_spaces, group, js_regex, trim, utf16_len},
    types::AskRequest,
    version::{parse_version, version_to_num},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameworkMention {
    pub framework: Framework,
    /// Version as written in the question ("2", "18.2"), or `None` if none was given.
    pub version: Option<String>,
    /// Byte range of the mention and its version.
    pub start: usize,
    pub end: usize,
}

const VERSION_SUFFIX: &str = r"(?:\s*(?:@|\bv(?:ersion)?\s*)?\s*(\d+(?:\.\d+){0,2})(?![\d]))";

static ALIAS_REGEXES: LazyLock<Vec<(Framework, Regex)>> = LazyLock::new(|| {
    Framework::ALL
        .into_iter()
        .flat_map(|framework| framework.aliases().iter().map(move |alias| (framework, alias)))
        .map(|(framework, alias)| {
            let optional = if alias.needs_version { "" } else { "?" };
            let pattern = format!(r"(?<![\w@/.-])(?:{})(?![\w]){VERSION_SUFFIX}{optional}", alias.pattern);
            (framework, js_regex(&pattern, if alias.case_sensitive { "" } else { "i" }))
        })
        .collect()
});

/// Finds every framework mentioned in a question, in order of appearance.
pub fn detect_frameworks(question: &str) -> Vec<FrameworkMention> {
    let mut by_start = BTreeMap::<usize, FrameworkMention>::new();
    for (framework, regex) in ALIAS_REGEXES.iter() {
        for captures in regex.captures_iter(question).map_while(Result::ok) {
            let Some(whole) = captures.get(0) else { continue };
            let version = captures.get(1).map(|m| m.as_str().to_owned());
            // Several aliases can hit the same spot; keep the one that also captured a version.
            let better = by_start
                .get(&whole.start())
                .is_none_or(|existing| existing.version.is_none() && version.is_some());
            if better {
                by_start.insert(
                    whole.start(),
                    FrameworkMention { framework: *framework, version, start: whole.start(), end: whole.end() },
                );
            }
        }
    }
    by_start.into_values().collect()
}

/// The mention a question is mainly about. A framework given with a version wins; TypeScript is
/// often only the language ("Vue 3 with TypeScript"), so any other framework wins over it.
pub fn primary_mention(mentions: &[FrameworkMention]) -> Option<&FrameworkMention> {
    mentions
        .iter()
        .find(|m| m.version.is_some())
        .or_else(|| mentions.iter().find(|m| m.framework != Framework::TypeScript))
        .or_else(|| mentions.first())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comparison {
    pub framework: Framework,
    /// Older version, as written.
    pub from: String,
    /// Newer version, as written.
    pub to: String,
}

const V: &str = r"v?(\d+(?:\.\d+){0,2})(?![\d.])";
static BETWEEN_RE: LazyLock<Regex> =
    LazyLock::new(|| js_regex(&format!(r"\b(?:between|from)\s+{V}\s+(?:and|to)\s+{V}"), "i"));
static FOLLOWED_BY_RE: LazyLock<Regex> =
    LazyLock::new(|| js_regex(&format!(r"^\s*(?:to|vs\.?|versus|and|->|→)\s*{V}"), "i"));

/// Detects "what changed" questions about two versions of one framework: "Vue 2 vs Vue 3",
/// "Next.js routing between 12 and 14", "Angular 12 → 17".
pub fn detect_comparison(question: &str) -> Option<Comparison> {
    let mentions = detect_frameworks(question);
    let framework = primary_mention(&mentions)?.framework;
    let versioned: Vec<(&str, usize)> = mentions
        .iter()
        .filter(|m| m.framework == framework)
        .filter_map(|m| m.version.as_deref().map(|v| (v, m.end)))
        .collect();
    let first = versioned.first().copied();
    let second = versioned.iter().find(|(v, _)| Some(*v) != first.map(|(f, _)| f));

    let (a, b) = if let (Some((a, _)), Some((b, _))) = (first, second) {
        (a.to_owned(), (*b).to_owned())
    } else if let Some(between) = BETWEEN_RE.exec(question) {
        (group(&between, 1).to_owned(), group(&between, 2).to_owned())
    } else {
        let (a, end) = first?;
        (a.to_owned(), group(&FOLLOWED_BY_RE.exec(&question[end..])?, 1).to_owned())
    };
    let (num_a, num_b) = (version_to_num(&a)?, version_to_num(&b)?);
    if num_a == num_b {
        return None;
    }
    let (from, to) = if num_a < num_b { (a, b) } else { (b, a) };
    Some(Comparison { framework, from, to })
}

static VERSION_WORD_RE: LazyLock<Regex> = LazyLock::new(|| js_regex(r"\bv?\d+(?:\.\d+){0,2}\b", ""));
static COMPARISON_PHRASES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"\bwhat(?:'s| has| is)?\s+(?:changed|different|new)\b",
        r"\b(?:how|what)\s+(?:does|do|did)\b.*?\bdiffer\b",
        r"\b(?:differences?|changes?|changed|migrat\w*|upgrad\w*|compared?|comparison)\b",
        r"\b(?:between|from|vs\.?|versus|to|and|in|of|for)\b",
        r"->|→",
    ]
    .map(|pattern| js_regex(pattern, "i"))
    .into()
});
static PUNCTUATION_RE: LazyLock<Regex> = LazyLock::new(|| js_regex(r"[?!.,:;]+", ""));

fn blank(regex: &Regex, text: &str) -> String {
    regex.replace_all_with(text, |_| " ".to_owned())
}

/// The subject of a "what changed" question, for retrieval: "What changed in v-model between Vue 2
/// and 3?" -> "v-model". Comparison wording otherwise pulls in generic migration pages.
pub fn comparison_topic(question: &str) -> String {
    let mut topic = question.to_owned();
    for mention in detect_frameworks(question).iter().rev() {
        topic.replace_range(mention.start..mention.end, " ");
    }
    topic = blank(&VERSION_WORD_RE, &topic);
    for phrase in COMPARISON_PHRASES.iter() {
        topic = blank(phrase, &topic);
    }
    let topic = collapse_spaces(&blank(&PUNCTUATION_RE, &topic));
    let topic = trim(&topic);
    if utf16_len(topic) >= 3 { topic.to_owned() } else { question.to_owned() }
}

/// "introduced", "added", "arrive"...: verbs that ask when something appeared.
const APPEARED: &str = r"(?:introduc(?:e|ed|es|ing)|add(?:ed|s)?|arriv(?:e|ed|es)|appear(?:ed|s)?|releas(?:e|ed)|land(?:ed|s)?|ship(?:ped|s)?|launch(?:ed)?|bec[ao]me|brought|start(?:ed)?|began)\b";

static SINCE_WHEN_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"\bsince\s+(?:when|which|what)\b".to_owned(),
        r"\bhow\s+long\s+ha(?:s|ve)\b".to_owned(),
        r"\b(?:in|from)\s+(?:which|what)\s+version\b".to_owned(),
        format!(r"\b(?:which|what)\s+(?:\w+\s+){{0,2}}?version\s+(?:\w+\s+){{0,3}}?(?:first\b|{APPEARED})"),
        format!(r"\bwhen\s+(?:was|were|did|has|have)\b.*?\b{APPEARED}"),
        r"\b(?:first|initially)\s+(?:introduced|added|appeared|released|shipped|supported|available)\b".to_owned(),
    ]
    .iter()
    .map(|pattern| js_regex(pattern, "i"))
    .collect()
});

/// Detects "since when?" questions: "When was useId added?", "Which Angular version introduced
/// signals?". These are answered from every indexed version.
pub fn is_since_when_question(question: &str) -> bool {
    SINCE_WHEN_PATTERNS.iter().any(|regex| regex.test(question))
}

/// Words around the subject of a "since when?" question.
const SINCE_FILLER: &str = " since when which what was were did does do has have had is are first initially get got \
support supported supports available the a an in to of for with by it its there been be version versions ";

static APPEARED_WORD: LazyLock<Regex> = LazyLock::new(|| js_regex(&format!("^{APPEARED}$"), "i"));
static MEMBER_RE: LazyLock<Regex> = LazyLock::new(|| js_regex(r"^\.\w", ""));
static PROPER_NOUN_RE: LazyLock<Regex> = LazyLock::new(|| js_regex(r"^ \p{Lu}", ""));
static LONE_VERSION_RE: LazyLock<Regex> =
    LazyLock::new(|| js_regex(r"(?<![\w.])v?\d+(?:\.\d+){0,2}(?![\w.])", ""));
static HOW_LONG_RE: LazyLock<Regex> = LazyLock::new(|| js_regex(r"\bhow\s+long\b", "i"));
static SINCE_PUNCTUATION_RE: LazyLock<Regex> = LazyLock::new(|| js_regex(r"[?!,:;]+", ""));

/// Subjects to look for, most specific first: with a product name built on the framework's name
/// ("Angular Elements", "React Server Components"), then without it ("Elements").
pub fn since_topics(question: &str) -> Vec<String> {
    let mut topics = vec![subject_of(question, true), since_topic(question)];
    topics.dedup();
    topics
}

/// The subject of a "since when?" question: "When did interceptors arrive in NestJS?" ->
/// "interceptors". Framework names that are part of an identifier stay ("express.json()").
pub fn since_topic(question: &str) -> String {
    subject_of(question, false)
}

fn subject_of(question: &str, keep_product_names: bool) -> String {
    let mut topic = question.to_owned();
    for mention in detect_frameworks(question).iter().rev() {
        let next = &topic[mention.end..];
        let is_member = MEMBER_RE.test(next);
        let is_product = keep_product_names && mention.version.is_none() && PROPER_NOUN_RE.test(next);
        if !is_member && !is_product {
            topic.replace_range(mention.start..mention.end, " ");
        }
    }
    let topic = blank(&SINCE_PUNCTUATION_RE, &blank(&HOW_LONG_RE, &blank(&LONE_VERSION_RE, &topic)));
    let words: Vec<&str> = topic
        .split(crate::js::is_js_space)
        .filter(|word| {
            !word.is_empty()
                && !SINCE_FILLER.contains(&format!(" {} ", word.to_lowercase()))
                && !APPEARED_WORD.test(word)
        })
        .collect();
    let subject = words.join(" ");
    let subject = trim(subject.trim_end_matches('.'));
    if utf16_len(subject) >= 2 { subject.to_owned() } else { question.to_owned() }
}

static ANGULARJS_RE: LazyLock<Regex> = LazyLock::new(|| {
    js_regex(r"(?<![\w@/.-])angular(?:\.?js(?![\w])|\s*(?:@|v(?:ersion)?\s*)?1(?:\.(?:\d+|x))*(?![\d.\w]))", "i")
});

/// Angular 1.x, i.e. AngularJS: a different framework, not an older Angular.
fn is_angularjs_version(version: &str) -> bool {
    parse_version(version).is_some_and(|v| v.major < 2)
}

/// Is this question about AngularJS ("AngularJS", "Angular 1.5", or Angular 1.x picked from the UI
/// or a package.json)? Not when Angular 2+ is named too: "migrate from AngularJS to Angular 17" is
/// answered from the Angular 17 docs, which cover upgrading.
pub fn is_angularjs_question(request: &AskRequest) -> bool {
    if request.framework == Some(Framework::Angular)
        && let Some(version) = request.version.as_deref().filter(|v| !v.is_empty())
    {
        return is_angularjs_version(version);
    }
    ANGULARJS_RE.test(&request.question)
        && !detect_frameworks(&request.question).iter().any(|m| {
            m.framework == Framework::Angular && m.version.as_deref().is_some_and(|v| !is_angularjs_version(v))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use Framework::*;

    #[test]
    fn detects_the_first_framework_and_its_version() {
        for (question, framework, version) in [
            ("How did computed properties work in Vue 2?", Vue, Some("2")),
            ("vue@2.7 filters", Vue, Some("2.7")),
            ("How did this work in Angular 12?", Angular, Some("12")),
            ("Angular v17 control flow", Angular, Some("17")),
            ("since when does Node have built-in fetch?", Node, None),
            ("node 18 fetch", Node, Some("18")),
            ("What changed in Next.js routing between 12 and 14?", NextJs, None),
            ("next 13 app router", NextJs, Some("13")),
            ("React 18 automatic batching", React, Some("18")),
            ("NestJS guards", NestJs, None),
            ("express.js 4 router", Express, Some("4")),
            ("Nuxt 3 server routes", Nuxt, Some("3")),
            ("How do runes work in Svelte 5?", Svelte, Some("5")),
            ("How did streams work in io.js 3?", Node, Some("3")),
            ("What are satisfies expressions in TypeScript 4.9?", TypeScript, Some("4.9")),
            ("TS 5 decorators", TypeScript, Some("5")),
        ] {
            let mentions = detect_frameworks(question);
            let first = mentions.first().map(|m| (m.framework, m.version.as_deref()));
            assert_eq!(first, Some((framework, version)), "{question}");
        }
    }

    #[test]
    fn ignores_everyday_words() {
        for question in [
            "How do I remove a DOM node?",
            "What's next after mounting?",
            "How should a component react to prop changes?",
            "Please express this as a function",
            "How do I set up SvelteKit routing?",
            "What is the TSLint replacement?",
        ] {
            assert_eq!(detect_frameworks(question), [], "{question}");
        }
    }

    #[test]
    fn returns_every_mention_in_order() {
        let found = detect_frameworks("Vue 2 vs Vue 3 reactivity, compared to React");
        let found: Vec<_> = found.iter().map(|m| (m.framework, m.version.as_deref())).collect();
        assert_eq!(found, [(Vue, Some("2")), (Vue, Some("3")), (React, None)]);
    }

    #[test]
    fn detects_comparisons_oldest_first() {
        for (question, framework, from, to) in [
            ("What changed in Vue 2 vs Vue 3 for v-model?", Vue, "2", "3"),
            ("What changed in Next.js routing between 12 and 14?", NextJs, "12", "14"),
            ("Angular 17 → 12 control flow", Angular, "12", "17"),
            ("Migrating from Node 16 to 20: what about fetch?", Node, "16", "20"),
            ("React 17 vs 18 batching", React, "17", "18"),
        ] {
            let expected = Comparison { framework, from: from.into(), to: to.into() };
            assert_eq!(detect_comparison(question), Some(expected), "{question}");
        }
        for question in
            ["How do computed properties work in Vue 2?", "Using Vue 3 with Node 18", "Vue 3 and Vue 3.0 setup"]
        {
            assert_eq!(detect_comparison(question), None, "{question}");
        }
    }

    #[test]
    fn recognizes_angularjs_but_leaves_angular_2_and_later_alone() {
        for question in [
            "How do I use $scope in AngularJS?",
            "angular.js directives with isolate scope",
            "How did controllers work in Angular 1.5?",
            "Angular 1.x digest cycle",
            "angular@1.8 filters",
        ] {
            assert!(is_angularjs_question(&AskRequest::question(question)), "{question}");
        }
        for question in [
            "How do signals work in Angular 19?",
            "Angular 12 lazy loading",
            "How do I migrate from AngularJS to Angular 17?",
        ] {
            assert!(!is_angularjs_question(&AskRequest::question(question)), "{question}");
        }
    }

    #[test]
    fn follows_an_explicit_angular_version() {
        let picked = |question: &str, version: &str| AskRequest {
            framework: Some(Angular),
            version: Some(version.into()),
            ..AskRequest::question(question)
        };
        assert!(is_angularjs_question(&picked("directives", "1.8.2")));
        assert!(!is_angularjs_question(&picked("AngularJS migration", "17")));
    }

    #[test]
    fn finds_what_a_question_is_mainly_about() {
        for (question, framework) in [
            ("How do I run a TypeScript file directly in Node 22?", Node),
            ("How do I type props in Vue with TypeScript?", Vue),
            ("TypeScript 5 decorators in NestJS", TypeScript),
            ("What are mapped types in TypeScript?", TypeScript),
            ("Next.js 14 on Node 18", NextJs),
        ] {
            let mentions = detect_frameworks(question);
            assert_eq!(primary_mention(&mentions).map(|m| m.framework), Some(framework), "{question}");
        }
    }

    #[test]
    fn keeps_only_the_subject_of_a_comparison() {
        for (question, topic) in [
            ("What changed in v-model between Vue 2 and 3?", "v-model"),
            ("What changed in Next.js routing between 12 and 14?", "routing"),
            ("Vue 2 vs Vue 3 reactivity", "reactivity"),
            ("Migrating from Node 16 to 20: what about fetch?", "what about fetch"),
            // Nothing left: the question itself.
            ("Vue 2 vs 3?", "Vue 2 vs 3?"),
        ] {
            assert_eq!(comparison_topic(question), topic);
        }
    }

    #[test]
    fn detects_since_when_questions() {
        for question in [
            "When did interceptors arrive in NestJS?",
            "Since when does Node have built-in fetch?",
            "since which version does TypeScript support satisfies?",
            "When was useId added to React?",
            "When were signals introduced in Angular?",
            "Which React version introduced createContext?",
            "What version of Node added fetch?",
            "In which version of Vue was Teleport introduced?",
            "How long has Next.js had middleware?",
            "When did standalone components become available in Angular?",
            "Was the App Router first introduced in Next.js 13?",
        ] {
            assert!(is_since_when_question(question), "{question}");
        }
        for question in [
            "How do interceptors work in NestJS?",
            "When is ngOnInit called?",
            "When was the component created in the lifecycle?",
            "How do I use addEventListener in React?",
            "What changed in v-model between Vue 2 and 3?",
            "Which version should I use for a new project?",
        ] {
            assert!(!is_since_when_question(question), "{question}");
        }
    }

    #[test]
    fn keeps_only_the_subject_of_a_since_when_question() {
        for (question, topic) in [
            ("When did interceptors arrive in NestJS?", "interceptors"),
            ("Since when does Node have built-in fetch?", "built-in fetch"),
            ("When was useId added to React?", "useId"),
            ("Which React version introduced createContext?", "createContext"),
            ("In which version of Vue was Teleport introduced?", "Teleport"),
            ("How long has Node 22 had fetch?", "fetch"),
            ("When was the @defer block added in Angular?", "@defer block"),
            // A framework name that is part of an identifier stays.
            ("When was React.memo introduced?", "React.memo"),
            ("When was express.json() added?", "express.json()"),
            // "add" only as a whole word: identifiers starting with it are kept.
            ("When was addEventListener supported?", "addEventListener"),
            ("Since when?", "Since when?"),
        ] {
            assert_eq!(since_topic(question), topic);
        }
        assert_eq!(since_topics("When was Angular Elements added?"), ["Angular Elements", "Elements"]);
        assert_eq!(since_topics("When was useId added to React?"), ["useId"]);
    }

    #[test]
    fn survives_questions_outside_ascii() {
        for question in ["Vue 2→3 é😀", "Depuis quand Vue 3 a-t-il « Teleport » ? 😀", "→", "Angular 12 → 17 ü"] {
            comparison_topic(question);
            since_topics(question);
            detect_comparison(question);
        }
    }
}
