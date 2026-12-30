use crate::{
    js::trim,
    llm::{ChatMessage, Role},
    types::{Citation, HistoryScope, ResolvedScope},
};

const PERSONA: &str = "You are Semver Sage, a wise and friendly expert on JavaScript framework documentation.";

const SHARED_RULES: &str = "\
- Cite the excerpts you rely on inline as [1], [2], ... right after the claim they support.
- Never write URLs or links: the sources are shown to the user next to your answer.
- If the excerpts do not contain the answer, say so plainly instead of guessing.
- Be concise. Prefer a short explanation plus a small code example in Markdown when helpful.
- Stay in character lightly (a calm sage), but clarity always comes first.";

fn range(c: &Citation) -> String {
    if c.first_version == c.last_version {
        format!("only in {}", c.first_version)
    } else {
        format!("{}–{}", c.first_version, c.last_version)
    }
}

fn version(scope: &ResolvedScope) -> &str {
    scope.version.as_deref().unwrap_or("null")
}

fn label(scope: &ResolvedScope) -> String {
    match scope.framework {
        Some(framework) => format!("{} {}", framework.label(), version(scope)),
        None => "the latest indexed version of each framework".to_owned(),
    }
}

fn render_context(citations: &[Citation]) -> String {
    citations
        .iter()
        .map(|c| {
            format!(
                "[{}] {} {} docs, \"{} › {}\" (this text appears in versions: {})\n{}",
                c.n,
                c.framework.label(),
                c.version,
                c.page_title,
                c.section,
                range(c),
                c.snippet
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n---\n\n")
}

/// Small models follow instructions near the end of the prompt best, so restate the citation format
/// (and the mode's main instruction, when there is one).
fn messages(system: String, citations: &[Citation], question: &str, instruction: &str) -> Vec<ChatMessage> {
    let user = format!(
        "Documentation excerpts:\n\n{}\n\nQuestion: {question}\n\n{instruction}Answer using only these excerpts. \
         Put the source number in brackets after each claim, for example: \"Register it globally with \
         Vue.filter() [1].\" Do not write any URLs.",
        render_context(citations)
    );
    vec![ChatMessage { role: Role::System, content: system }, ChatMessage { role: Role::User, content: user }]
}

pub fn build_messages(question: &str, scope: &ResolvedScope, citations: &[Citation]) -> Vec<ChatMessage> {
    let system = format!(
        "{PERSONA}\nAnswer the question for {} using ONLY the numbered documentation excerpts provided.\nRules:\n\
         {SHARED_RULES}\n- Mind the version: never describe APIs from other versions as if they apply here.",
        label(scope)
    );
    messages(system, citations, question, "")
}

/// "Since when?" mode: the answer's first line, written by the API rather than the LLM so it always
/// matches the search ("**Since Node.js 16.**"). `None` when the search found nothing.
pub fn since_answer_start(scope: &ResolvedScope, history: &HistoryScope) -> Option<String> {
    let (earliest, name) = (history.earliest.as_deref()?, scope.framework?.label());
    Some(if earliest == history.oldest {
        format!("**At least since {name} {earliest}**, the oldest docs indexed.\n\n")
    } else {
        format!("**Since {name} {earliest}.**\n\n")
    })
}

/// "Since when?" mode: excerpts come from every indexed version, oldest first. When the search
/// found the subject, the answer already starts with `since_answer_start` and the LLM only
/// describes it; a small model otherwise mixes up the earliest version with a later "Added in".
pub fn build_since_messages(
    question: &str,
    scope: &ResolvedScope,
    history: &HistoryScope,
    citations: &[Citation],
) -> Vec<ChatMessage> {
    let name = scope.framework.map_or("the framework", |f| f.label());
    let start = match since_answer_start(scope, history) {
        Some(start) => format!(
            "The first line of your answer is already written: {} Continue after it without repeating it, and never \
             say it appeared in another version: later excerpts (migration guides, API changes) describe changes to \
             something that already existed.",
            trim(&start)
        ),
        None => "The search found no clear mention of it: say so, and what the excerpts do show.".to_owned(),
    };
    let system = format!(
        "{PERSONA}\nThe user asks since which version something exists in {name}. The indexed {name} docs go from \
         version {} to {}.\n{start}\nRules:\n\
         - If an excerpt states a more precise release (\"Added in: v17.5.0, v16.15.0\", \"new in 16.8\"), give it, \
         and mention backports or experimental stages it describes.\n{SHARED_RULES}",
        history.oldest,
        version(scope)
    );
    // A 3B model asked how a feature "evolved" invents milestones; describing the oldest excerpt is safe.
    let instruction = "The excerpts go from the oldest version to the newest. In one or two sentences, say what it \
        is, as the oldest excerpt describes it, and cite it. If an excerpt calls it experimental or behind a flag, or \
        gives a precise release (\"Added in: ...\"), say so. Do not describe later versions. Keep it under 60 words.\n";
    messages(system, citations, question, instruction)
}

/// Compare mode: explain what changed from `from` to `to`, using excerpts from both versions.
pub fn build_compare_messages(
    question: &str,
    from: &ResolvedScope,
    to: &ResolvedScope,
    citations: &[Citation],
) -> Vec<ChatMessage> {
    let system = format!(
        "{PERSONA}\nThe user wants to know what changed between {} and {}.\n\
         Use ONLY the numbered documentation excerpts; each says which version it comes from.\n\
         Structure the answer as three short parts with bold labels: **In {}**, **In {}**, and **What changed** (end \
         with a one-line migration hint when it applies).\nRules:\n{SHARED_RULES}\n\
         - Only claim a difference the excerpts show; if they look the same, say the docs describe no change.",
        label(from),
        label(to),
        version(from),
        version(to)
    );
    messages(system, citations, question, "")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Framework, types::ScopeSource};

    fn scope(version: &str) -> ResolvedScope {
        ResolvedScope {
            framework: Some(Framework::Vue),
            requested_version: Some(version.into()),
            version: Some(version.into()),
            source: ScopeSource::Question,
            note: None,
        }
    }

    fn no_framework() -> ResolvedScope {
        ResolvedScope { framework: None, requested_version: None, version: None, source: ScopeSource::None, note: None }
    }

    fn citation(n: usize, version: &str, first: &str, last: &str) -> Citation {
        Citation {
            n,
            framework: Framework::Vue,
            version: version.into(),
            first_version: first.into(),
            last_version: last.into(),
            url: "https://x".into(),
            page_title: "Filters".into(),
            section: "Usage".into(),
            snippet: format!("snippet {n}"),
        }
    }

    fn history(earliest: Option<&str>, oldest: &str) -> HistoryScope {
        HistoryScope { earliest: earliest.map(Into::into), oldest: oldest.into() }
    }

    #[test]
    fn scopes_the_answer_and_numbers_the_sources() {
        let sources = [citation(1, "2", "2", "3"), citation(2, "2", "2", "2")];
        let messages = build_messages("How do filters work?", &scope("2"), &sources);
        let (system, user) = (&messages[0].content, &messages[1].content);
        assert!(system.contains("Answer the question for Vue 2 using"));
        assert!(system.contains("Never write URLs"));
        assert!(user.contains("[1] Vue 2 docs, \"Filters › Usage\" (this text appears in versions: 2–3)\nsnippet 1"));
        assert!(user.contains("(this text appears in versions: only in 2)"));
        assert!(user.find("Question: How do filters work?") < user.find("[1]."));
        assert!(!user.contains("oldest excerpt"));
        assert!(build_messages("q", &no_framework(), &[])[0].content.contains("latest indexed version of each"));
    }

    #[test]
    fn compare_mode_asks_for_before_after_and_what_changed() {
        let system = &build_compare_messages("v-model?", &scope("2"), &scope("3"), &[])[0].content;
        assert!(system.contains("what changed between Vue 2 and Vue 3"));
        assert!(system.contains("**In 2**, **In 3**, and **What changed**"));
    }

    #[test]
    fn the_verdict_is_written_only_when_something_was_found() {
        let start = |scope: &ResolvedScope, earliest| since_answer_start(scope, &history(earliest, "1"));
        assert_eq!(start(&scope("3"), Some("2")).as_deref(), Some("**Since Vue 2.**\n\n"));
        assert_eq!(
            start(&scope("3"), Some("1")).as_deref(),
            Some("**At least since Vue 1**, the oldest docs indexed.\n\n")
        );
        assert_eq!(start(&scope("3"), None), None);
        assert_eq!(start(&no_framework(), Some("2")), None);
    }

    #[test]
    fn since_mode_continues_the_written_line_with_the_oldest_excerpt() {
        let sources = [citation(1, "1", "1", "1"), citation(2, "3", "2", "3")];
        let messages =
            build_since_messages("When was Teleport added?", &scope("3"), &history(Some("2"), "1"), &sources);
        let (system, user) = (&messages[0].content, &messages[1].content);
        assert!(system.contains("since which version something exists in Vue"));
        assert!(system.contains("from version 1 to 3"));
        assert!(system.contains("already written: **Since Vue 2.** Continue after it without repeating it"));
        assert!(system.contains("Added in: v17.5.0, v16.15.0"));
        assert!(user.find("as the oldest excerpt describes it") > user.find("Question: When was Teleport added?"));

        let nothing = &build_since_messages("q", &scope("3"), &history(None, "1"), &[])[0].content;
        assert!(nothing.contains("found no clear mention of it"));
        assert!(!nothing.contains("already written"));
    }
}
