use std::sync::LazyLock;

use fancy_regex::Regex;

use crate::{
    Framework,
    detect::{detect_comparison, detect_frameworks, primary_mention},
    js::{JsRegex, js_regex, trim},
    types::{AskRequest, IndexedVersion, ResolvedScope, ScopeSource},
    version::{ParsedVersion, parse_version},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchScope {
    pub public: ResolvedScope,
    /// Version to filter on; `None` means "latest indexed version of every framework".
    pub version_num: Option<i32>,
}

static BARE_MAJOR_RE: LazyLock<Regex> =
    LazyLock::new(|| js_regex(r"^\s*(?:v\s*)?\d+(?:\.[x*]){0,2}\s*$", "i"));

/// A bare major ("16", "v16", "16.x") means its newest release: with minors indexed, "React 16"
/// must map to 16.14, not 16.0.
fn requested_version_num(requested: &str, parsed: ParsedVersion) -> i32 {
    if BARE_MAJOR_RE.test(requested) {
        ParsedVersion { minor: 999, patch: 999, ..parsed }.to_num()
    } else {
        parsed.to_num()
    }
}

/// Decides which framework + indexed docs version a question is about. Explicit request fields win
/// over what's detected in the question; a requested version maps to the newest indexed version at
/// or below it (e.g. "2.6" -> "2" when majors are indexed).
pub fn resolve_scope(request: &AskRequest, indexed: &[IndexedVersion]) -> SearchScope {
    let mentions = detect_frameworks(&request.question);
    let detected = primary_mention(&mentions).map(|m| m.framework);
    let Some(framework) = request.framework.or(detected) else {
        return SearchScope {
            public: ResolvedScope {
                framework: None,
                requested_version: None,
                version: None,
                source: ScopeSource::None,
                note: None,
            },
            version_num: None,
        };
    };

    let source = if request.framework.is_some() { ScopeSource::Request } else { ScopeSource::Question };
    let requested = request
        .version
        .as_deref()
        .map(trim)
        .filter(|v| !v.is_empty())
        .or_else(|| mentions.iter().filter(|m| m.framework == framework).find_map(|m| m.version.as_deref()))
        .map(str::to_owned);
    let label = framework.label();
    let mut available: Vec<&IndexedVersion> = indexed.iter().filter(|v| v.framework == framework).collect();
    available.sort_by_key(|v| v.version_num);

    let Some(latest) = available.last() else {
        return SearchScope {
            public: ResolvedScope {
                framework: Some(framework),
                requested_version: requested,
                version: None,
                source,
                note: Some(format!("{label} docs aren't indexed yet.")),
            },
            version_num: None,
        };
    };

    let Some((requested, parsed)) = requested.as_deref().and_then(|r| Some((r, parse_version(r)?))) else {
        return SearchScope {
            public: ResolvedScope {
                framework: Some(framework),
                requested_version: None,
                version: Some(latest.version.clone()),
                source: if requested.is_some() { source } else { ScopeSource::Latest },
                note: None,
            },
            version_num: Some(latest.version_num),
        };
    };

    let wanted = requested_version_num(requested, parsed);
    let found = available.iter().rev().find(|v| v.version_num <= wanted).unwrap_or(&available[0]);
    let same_major = parse_version(&found.version).is_some_and(|v| v.major == parsed.major);
    let note = (!same_major).then(|| {
        let list: Vec<&str> = available.iter().map(|v| v.version.as_str()).collect();
        format!(
            "{label} {requested} isn't indexed (indexed: {}); answering from {label} {}.",
            list.join(", "),
            found.version
        )
    });
    SearchScope {
        public: ResolvedScope {
            framework: Some(framework),
            requested_version: Some(requested.to_owned()),
            version: Some(found.version.clone()),
            source,
            note,
        },
        version_num: Some(found.version_num),
    }
}

/// Compare mode: two indexed versions of one framework, oldest first, or `None` when the request
/// isn't a comparison (or both versions map to the same indexed docs).
pub fn resolve_comparison(request: &AskRequest, indexed: &[IndexedVersion]) -> Option<(SearchScope, SearchScope)> {
    let (framework, versions, source): (Framework, _, _) =
        if let Some(other) = request.compare_version.as_deref().filter(|v| !v.is_empty()) {
            let base = resolve_scope(request, indexed).public;
            let version = base.version?;
            let first = base.requested_version.unwrap_or(version);
            (base.framework?, [first, other.to_owned()], ScopeSource::Request)
        } else {
            let detected = detect_comparison(&request.question)?;
            if request.framework.is_some_and(|f| f != detected.framework) {
                return None;
            }
            (detected.framework, [detected.from, detected.to], ScopeSource::Question)
        };

    let [a, b] = versions.map(|version| {
        let request = AskRequest {
            framework: Some(framework),
            version: Some(version),
            ..AskRequest::question(&request.question)
        };
        let mut scope = resolve_scope(&request, indexed);
        scope.public.source = source;
        scope
    });
    let (num_a, num_b) = (a.version_num?, b.version_num?);
    match num_a.cmp(&num_b) {
        std::cmp::Ordering::Less => Some((a, b)),
        std::cmp::Ordering::Equal => None,
        std::cmp::Ordering::Greater => Some((b, a)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::version::version_to_num;
    use Framework::*;

    fn rows(versions: &[(Framework, &str)]) -> Vec<IndexedVersion> {
        versions
            .iter()
            .map(|(framework, version)| IndexedVersion {
                framework: *framework,
                version: (*version).into(),
                version_num: version_to_num(version).unwrap(),
                docs_base_url: String::new(),
                chunk_count: 1,
                ingested_at: String::new(),
            })
            .collect()
    }

    fn indexed() -> Vec<IndexedVersion> {
        rows(&[(Vue, "2"), (Vue, "3"), (NextJs, "13.5"), (NextJs, "14.2")])
    }

    fn scope(question: &str) -> ResolvedScope {
        resolve_scope(&AskRequest::question(question), &indexed()).public
    }

    fn explicit(question: &str, framework: Framework, version: &str) -> AskRequest {
        AskRequest { framework: Some(framework), version: Some(version.into()), ..AskRequest::question(question) }
    }

    #[test]
    fn uses_the_framework_and_version_from_the_question() {
        assert_eq!(
            scope("How do filters work in Vue 2.6?"),
            ResolvedScope {
                framework: Some(Vue),
                requested_version: Some("2.6".into()),
                version: Some("2".into()),
                source: ScopeSource::Question,
                note: None,
            }
        );
    }

    #[test]
    fn lets_explicit_request_fields_win() {
        let found = resolve_scope(&explicit("Vue 2 filters?", Vue, "3"), &indexed()).public;
        assert_eq!((found.version.as_deref(), found.source), (Some("3"), ScopeSource::Request));
    }

    #[test]
    fn defaults_to_the_latest_indexed_version() {
        let found = scope("Next.js middleware");
        assert_eq!((found.version.as_deref(), found.source), (Some("14.2"), ScopeSource::Latest));
    }

    #[test]
    fn picks_the_newest_indexed_version_at_or_below_the_requested_one() {
        assert_eq!(scope("next 14.0 caching").version.as_deref(), Some("13.5"));
    }

    #[test]
    fn maps_a_bare_major_to_its_newest_indexed_minor() {
        let minors = rows(&[(React, "15.6"), (React, "16.0"), (React, "16.8"), (React, "16.14"), (React, "17")]);
        for question in ["React 16 context", "React v16 context", "React 16.x context"] {
            let found = resolve_scope(&AskRequest::question(question), &minors).public;
            assert_eq!((found.version.as_deref(), found.note), (Some("16.14"), None), "{question}");
        }
        let picked = resolve_scope(&explicit("context", React, "16"), &minors).public;
        assert_eq!(picked.version.as_deref(), Some("16.14"));
    }

    #[test]
    fn keeps_an_explicit_minor_and_maps_an_unindexed_one_to_the_closest_older() {
        let minors = rows(&[(React, "0.14"), (React, "16.0"), (React, "16.8"), (React, "16.14")]);
        for (question, version) in [
            ("hooks in React 16.8", "16.8"),
            ("hooks in React 16.9.0", "16.8"),
            ("mixins in React 0.14", "0.14"),
            ("mixins in React 0", "0.14"),
        ] {
            let found = resolve_scope(&AskRequest::question(question), &minors).public;
            assert_eq!(found.version.as_deref(), Some(version), "{question}");
        }
    }

    #[test]
    fn explains_when_the_requested_major_is_not_indexed() {
        let found = scope("Vue 1 directives");
        assert_eq!(found.version.as_deref(), Some("2"));
        assert_eq!(found.note.as_deref(), Some("Vue 1 isn't indexed (indexed: 2, 3); answering from Vue 2."));
    }

    #[test]
    fn flags_frameworks_without_docs() {
        let found = scope("Angular 12 forms");
        assert_eq!((found.framework, found.version), (Some(Angular), None));
        assert_eq!(found.note.as_deref(), Some("Angular docs aren't indexed yet."));
    }

    #[test]
    fn searches_everything_when_no_framework_is_named() {
        let found = resolve_scope(&AskRequest::question("how do I lazy load?"), &indexed());
        assert_eq!((found.public.framework, found.version_num), (None, None));
        assert_eq!(found.public.source, ScopeSource::None);
    }

    fn versions(request: &AskRequest) -> Option<[Option<String>; 2]> {
        resolve_comparison(request, &indexed()).map(|(a, b)| [a.public.version, b.public.version])
    }

    #[test]
    fn compares_two_versions_oldest_first() {
        let expected = Some([Some("2".to_owned()), Some("3".to_owned())]);
        assert_eq!(versions(&AskRequest::question("Vue 3 vs Vue 2 v-model")), expected);
        let picked = AskRequest { compare_version: Some("3".into()), ..explicit("v-model", Vue, "2") };
        assert_eq!(versions(&picked), expected);
        let (from, _) = resolve_comparison(&picked, &indexed()).unwrap();
        assert_eq!(from.public.source, ScopeSource::Request);
    }

    #[test]
    fn is_not_a_comparison_when_both_versions_map_to_the_same_docs() {
        assert_eq!(versions(&AskRequest::question("Vue 2.6 vs 2.7 filters")), None);
        assert_eq!(versions(&AskRequest::question("Vue 2 filters")), None);
    }
}
