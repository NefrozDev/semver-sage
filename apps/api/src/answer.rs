//! Turns a question into the events of its answer: scope, sources, the LLM's tokens, done.

use std::{sync::Arc, time::Instant};

use async_stream::stream;
use futures::{
    FutureExt, Stream, StreamExt,
    future::{BoxFuture, try_join},
    pin_mut,
};
use semver_sage_core::{
    Framework,
    detect::{comparison_topic, is_angularjs_question, is_since_when_question, since_topics},
    llm::{ChatMessage, LlmProvider},
    notices::ANGULARJS_NOTICE,
    prompt::{build_compare_messages, build_messages, build_since_messages, since_answer_start},
    retriever::{DEFAULT_TOP_K, HistoryResult, Retriever},
    scope::{SearchScope, resolve_comparison, resolve_scope},
    types::{AskEvent, AskRequest, Citation, IndexedVersion, ResolvedScope, ScopeSource},
};

/// Sources per version in compare mode (two versions share the usual budget of ~8).
const COMPARE_TOP_K: i64 = 4;

/// What answering needs from the index: the `Retriever`, or a fake in tests.
pub trait Retrieval: Send + Sync {
    fn indexed_versions(&self) -> BoxFuture<'_, anyhow::Result<Vec<IndexedVersion>>>;
    fn search<'a>(
        &'a self,
        question: &'a str,
        scope: &'a SearchScope,
        top_k: i64,
    ) -> BoxFuture<'a, anyhow::Result<Vec<Citation>>>;
    fn search_history<'a>(
        &'a self,
        question: &'a str,
        topics: &'a [String],
        scope: &'a SearchScope,
    ) -> BoxFuture<'a, anyhow::Result<Option<HistoryResult>>>;
}

impl Retrieval for Retriever {
    fn indexed_versions(&self) -> BoxFuture<'_, anyhow::Result<Vec<IndexedVersion>>> {
        self.indexed_versions().boxed()
    }

    fn search<'a>(
        &'a self,
        question: &'a str,
        scope: &'a SearchScope,
        top_k: i64,
    ) -> BoxFuture<'a, anyhow::Result<Vec<Citation>>> {
        self.search(question, scope, top_k).boxed()
    }

    fn search_history<'a>(
        &'a self,
        question: &'a str,
        topics: &'a [String],
        scope: &'a SearchScope,
    ) -> BoxFuture<'a, anyhow::Result<Option<HistoryResult>>> {
        self.search_history(question, topics, scope).boxed()
    }
}

/// What was found for a question, before the LLM speaks.
struct Found {
    scope: ResolvedScope,
    /// The scope event, for the client.
    event: AskEvent,
    citations: Vec<Citation>,
    messages: Vec<ChatMessage>,
    /// Written before the LLM's tokens ("since when?" verdict).
    answer_start: Option<String>,
}

async fn find(retrieval: &dyn Retrieval, request: &AskRequest, indexed: &[IndexedVersion]) -> anyhow::Result<Found> {
    let question = request.question.as_str();
    if let Some((from, to)) = resolve_comparison(request, indexed) {
        // Search for the subject ("v-model"), not the comparison wording, which drags in migration pages.
        let topic = comparison_topic(question);
        let (before, after) =
            try_join(retrieval.search(&topic, &from, COMPARE_TOP_K), retrieval.search(&topic, &to, COMPARE_TOP_K))
                .await?;
        let citations: Vec<Citation> =
            before.into_iter().chain(after).zip(1..).map(|(citation, n)| Citation { n, ..citation }).collect();
        return Ok(Found {
            messages: build_compare_messages(question, &from.public, &to.public, &citations),
            event: AskEvent::Scope { scope: from.public.clone(), compare: Some(to.public), history: None },
            scope: from.public,
            citations,
            answer_start: None,
        });
    }

    let scope = resolve_scope(request, indexed);
    // "Since when?" questions search every version up to the scope's, not just that one.
    let history = if is_since_when_question(question) {
        retrieval.search_history(question, &since_topics(question), &scope).await?
    } else {
        None
    };
    if let Some(HistoryResult { citations, range }) = history {
        let scope = scope.public;
        return Ok(Found {
            messages: build_since_messages(question, &scope, &range, &citations),
            answer_start: since_answer_start(&scope, &range),
            event: AskEvent::Scope { scope: scope.clone(), compare: None, history: Some(range) },
            scope,
            citations,
        });
    }

    let citations = retrieval.search(question, &scope, DEFAULT_TOP_K).await?;
    let scope = scope.public;
    Ok(Found {
        messages: build_messages(question, &scope, &citations),
        event: AskEvent::Scope { scope: scope.clone(), compare: None, history: None },
        scope,
        citations,
        answer_start: None,
    })
}

fn angularjs_scope(request: AskRequest) -> AskEvent {
    AskEvent::Scope {
        scope: ResolvedScope {
            framework: Some(Framework::Angular),
            requested_version: Some(request.version.unwrap_or_else(|| "1.x".into())),
            version: None,
            source: if request.framework.is_some() { ScopeSource::Request } else { ScopeSource::Question },
            note: Some("AngularJS (1.x) is a separate framework from Angular 2+.".into()),
        },
        compare: None,
        history: None,
    }
}

/// Dropping the stream stops the search and the LLM.
pub fn answer(
    retrieval: Arc<dyn Retrieval>,
    llm: Arc<dyn LlmProvider>,
    request: AskRequest,
) -> impl Stream<Item = AskEvent> + Send {
    stream! {
        let started = Instant::now();
        let done = |model: &str| AskEvent::Done {
            model: model.to_owned(),
            elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        };
        let failed = |error: anyhow::Error| {
            tracing::error!("Search failed: {error:#}");
            AskEvent::Error { message: "The search failed. Try again in a moment.".into() }
        };

        let indexed = match retrieval.indexed_versions().await {
            Ok(indexed) => indexed,
            Err(error) => {
                yield failed(error);
                return;
            }
        };
        if indexed.is_empty() {
            yield AskEvent::Error { message: "No docs are indexed yet. Run `npm run ingest:vue` first.".into() };
            return;
        }
        if is_angularjs_question(&request) {
            yield angularjs_scope(request);
            yield AskEvent::Citations { citations: vec![] };
            yield AskEvent::Token { text: ANGULARJS_NOTICE.into() };
            yield done("none");
            return;
        }

        let found = match find(retrieval.as_ref(), &request, &indexed).await {
            Ok(found) => found,
            Err(error) => {
                yield failed(error);
                return;
            }
        };
        yield found.event;
        let nothing_found = found.citations.is_empty();
        yield AskEvent::Citations { citations: found.citations };
        if nothing_found {
            let place = found.scope.framework.map_or_else(
                || "my scrolls".to_owned(),
                |framework| format!("the {} docs I hold", framework.label()),
            );
            yield AskEvent::Token {
                text: format!(
                    "I searched {place}, but found nothing on this. Try rephrasing, or pick another version."
                ),
            };
            yield done("none");
            return;
        }

        // The verdict goes out with the LLM's first token, not before: the first token switches the
        // UI to "speaking", and a cold model can take minutes to start, which looked like an answer
        // that never ended.
        let mut verdict = found.answer_start;
        let tokens = llm.stream(found.messages);
        pin_mut!(tokens);
        while let Some(token) = tokens.next().await {
            match token {
                Ok(text) => yield AskEvent::Token { text: verdict.take().unwrap_or_default() + &text },
                Err(error) => {
                    tracing::error!("LLM failed: {error:#}");
                    if let Some(text) = verdict.take() {
                        yield AskEvent::Token { text };
                    }
                    yield AskEvent::Error {
                        message: format!("{error}. The sources found are still listed below."),
                    };
                    return;
                }
            }
        }
        if let Some(text) = verdict {
            yield AskEvent::Token { text };
        }
        yield done(&llm.name());
    }
}

#[cfg(test)]
mod tests {
    use semver_sage_core::types::HistoryScope;

    use super::*;
    use crate::fakes::{FakeLlm, FakeRetrieval, citation};

    async fn ask(retrieval: &Arc<FakeRetrieval>, llm: &Arc<FakeLlm>, question: &str) -> Vec<AskEvent> {
        answer(retrieval.clone(), llm.clone(), AskRequest::question(question)).collect().await
    }

    fn kinds(events: &[AskEvent]) -> Vec<&'static str> {
        events
            .iter()
            .map(|event| match event {
                AskEvent::Scope { .. } => "scope",
                AskEvent::Citations { .. } => "citations",
                AskEvent::Token { .. } => "token",
                AskEvent::Done { .. } => "done",
                AskEvent::Error { .. } => "error",
            })
            .collect()
    }

    fn tokens(events: &[AskEvent]) -> Vec<&str> {
        events
            .iter()
            .filter_map(|e| if let AskEvent::Token { text } = e { Some(text.as_str()) } else { None })
            .collect()
    }

    fn vue(requested: Option<&str>, version: &str, source: ScopeSource) -> ResolvedScope {
        ResolvedScope {
            framework: Some(Framework::Vue),
            requested_version: requested.map(Into::into),
            version: Some(version.into()),
            source,
            note: None,
        }
    }

    fn with_history(earliest: Option<&str>, oldest: &str) -> Arc<FakeRetrieval> {
        let range = HistoryScope { earliest: earliest.map(Into::into), oldest: oldest.into() };
        let history = HistoryResult { citations: vec![citation("2", 1), citation("3", 2)], range };
        Arc::new(FakeRetrieval { history: Some(history), ..FakeRetrieval::new(0) })
    }

    const SINCE: &str = "When was v-model added to Vue?";

    #[tokio::test]
    async fn streams_scope_citations_the_answer_and_done() {
        let (retrieval, llm) =
            (Arc::new(FakeRetrieval::new(2)), Arc::new(FakeLlm::saying(&["Use ", "Vue.filter [1]."])));
        let events = ask(&retrieval, &llm, "How do filters work in Vue 2?").await;

        assert_eq!(kinds(&events), ["scope", "citations", "token", "token", "done"]);
        let scope = vue(Some("2"), "2", ScopeSource::Question);
        assert_eq!(events[0], AskEvent::Scope { scope, compare: None, history: None });
        assert!(matches!(&events[4], AskEvent::Done { model, .. } if model == "fake/llm"));
        assert_eq!(
            *retrieval.searches.lock().unwrap(),
            [("How do filters work in Vue 2?".into(), Some("2".into()), DEFAULT_TOP_K)]
        );
        // The prompt carries the question and the numbered sources.
        let calls = llm.calls.lock().unwrap();
        let prompt = &calls[0].last().unwrap().content;
        assert!(prompt.contains("[2] Vue 2 docs"));
        assert!(prompt.contains("Question: How do filters work in Vue 2?"));
        assert!(retrieval.history_searches.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn compares_two_versions_searching_each_for_the_topic_and_numbering_sources_across_both() {
        let (retrieval, llm) = (Arc::new(FakeRetrieval::new(2)), Arc::new(FakeLlm::saying(&["Changed."])));
        let events = ask(&retrieval, &llm, "What changed in v-model between Vue 2 and 3?").await;

        let AskEvent::Scope { scope, compare: Some(compare), .. } = &events[0] else { panic!("{:?}", events[0]) };
        assert_eq!((scope.version.as_deref(), compare.version.as_deref()), (Some("2"), Some("3")));
        assert_eq!(
            *retrieval.searches.lock().unwrap(),
            [("v-model".into(), Some("2".into()), 4), ("v-model".into(), Some("3".into()), 4)]
        );
        let AskEvent::Citations { citations } = &events[1] else { panic!("{:?}", events[1]) };
        let numbered: Vec<_> = citations.iter().map(|c| (c.n, c.version.as_str())).collect();
        assert_eq!(numbered, [(1, "2"), (2, "2"), (3, "3"), (4, "3")]);
        assert!(llm.calls.lock().unwrap()[0][0].content.contains("what changed between Vue 2 and Vue 3"));
    }

    #[tokio::test]
    async fn answers_since_when_questions_from_every_version() {
        let (retrieval, llm) = (with_history(Some("2"), "2"), Arc::new(FakeLlm::saying(&["It was a directive."])));
        let events = ask(&retrieval, &llm, SINCE).await;

        assert_eq!(kinds(&events), ["scope", "citations", "token", "done"]);
        let range = retrieval.history.clone().unwrap().range;
        let scope = vue(None, "3", ScopeSource::Latest);
        assert_eq!(events[0], AskEvent::Scope { scope, compare: None, history: Some(range) });
        assert_eq!(events[1], AskEvent::Citations { citations: vec![citation("2", 1), citation("3", 2)] });
        // The verdict is written by the API, so it always matches the search. It goes out with the
        // LLM's first token: earlier, the UI showed "speaking" while a cold model took minutes to start.
        assert_eq!(tokens(&events), ["**At least since Vue 2**, the oldest docs indexed.\n\nIt was a directive."]);
        assert_eq!(*retrieval.history_searches.lock().unwrap(), [(vec!["v-model".to_owned()], Some(3_000_000))]);
        assert!(retrieval.searches.lock().unwrap().is_empty());
        let calls = llm.calls.lock().unwrap();
        assert!(calls[0][0].content.contains("since which version something exists in Vue"));
        assert!(calls[0][0].content.contains("already written: **At least since Vue 2**, the oldest docs indexed."));
    }

    #[tokio::test]
    async fn sends_the_verdict_only_once() {
        let events = ask(&with_history(Some("2"), "1"), &Arc::new(FakeLlm::saying(&["A", "B"])), SINCE).await;
        assert_eq!(tokens(&events), ["**Since Vue 2.**\n\nA", "B"]);
    }

    #[tokio::test]
    async fn still_shows_the_verdict_when_the_llm_fails_or_says_nothing() {
        let failed = ask(&with_history(Some("2"), "1"), &Arc::new(FakeLlm::failing("LLM down")), SINCE).await;
        assert_eq!(kinds(&failed), ["scope", "citations", "token", "error"]);
        assert_eq!(tokens(&failed), ["**Since Vue 2.**\n\n"]);

        let silent = ask(&with_history(Some("2"), "1"), &Arc::new(FakeLlm::default()), SINCE).await;
        assert_eq!(kinds(&silent), ["scope", "citations", "token", "done"]);
    }

    #[tokio::test]
    async fn lets_the_llm_answer_alone_without_evidence() {
        let events = ask(&with_history(None, "2"), &Arc::new(FakeLlm::saying(&["Not found."])), SINCE).await;
        assert_eq!(tokens(&events), ["Not found."]);
    }

    #[tokio::test]
    async fn falls_back_to_the_usual_search_when_the_history_has_nothing() {
        let (retrieval, llm) = (Arc::new(FakeRetrieval::new(1)), Arc::new(FakeLlm::saying(&["Hm."])));
        let events = ask(&retrieval, &llm, SINCE).await;

        assert_eq!(retrieval.history_searches.lock().unwrap().len(), 1);
        assert_eq!(retrieval.searches.lock().unwrap().len(), 1);
        assert!(matches!(events[0], AskEvent::Scope { history: None, .. }));
        assert!(llm.calls.lock().unwrap()[0][0].content.contains("Answer the question for Vue 3"));
    }

    #[tokio::test]
    async fn says_it_found_nothing_without_calling_the_llm() {
        let llm = Arc::new(FakeLlm::saying(&["x"]));
        let events = ask(&Arc::new(FakeRetrieval::new(0)), &llm, "Vue 3 quantum entanglement").await;

        assert_eq!(kinds(&events), ["scope", "citations", "token", "done"]);
        assert!(tokens(&events)[0].contains("the Vue docs I hold, but found nothing"));
        assert!(matches!(&events[3], AskEvent::Done { model, .. } if model == "none"));
        assert!(llm.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn answers_angularjs_questions_with_the_fixed_notice() {
        let (retrieval, llm) = (Arc::new(FakeRetrieval::new(1)), Arc::new(FakeLlm::saying(&["x"])));
        let events = ask(&retrieval, &llm, "How do I use $scope in AngularJS?").await;

        assert_eq!(kinds(&events), ["scope", "citations", "token", "done"]);
        let AskEvent::Scope { scope, .. } = &events[0] else { panic!("{:?}", events[0]) };
        assert_eq!((scope.framework, scope.version.as_deref()), (Some(Framework::Angular), None));
        assert!(scope.note.as_deref().unwrap().contains("separate framework"));
        assert_eq!(tokens(&events), [ANGULARJS_NOTICE]);
        assert!(retrieval.searches.lock().unwrap().is_empty());
        assert!(llm.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn reports_an_empty_index() {
        let empty = Arc::new(FakeRetrieval { versions: vec![], ..FakeRetrieval::new(0) });
        let events = ask(&empty, &Arc::new(FakeLlm::default()), "anything").await;
        assert!(matches!(&events[..], [AskEvent::Error { message }] if message.contains("No docs are indexed")));
    }

    #[tokio::test]
    async fn turns_an_llm_failure_into_an_error_event_keeping_the_sources() {
        let llm = Arc::new(FakeLlm::failing("Can't reach the LLM"));
        let events = ask(&Arc::new(FakeRetrieval::new(1)), &llm, "Vue 2 filters").await;

        assert_eq!(kinds(&events), ["scope", "citations", "error"]);
        let message = "Can't reach the LLM. The sources found are still listed below.".to_owned();
        assert_eq!(events[2], AskEvent::Error { message });
    }

    #[tokio::test]
    async fn never_details_a_database_failure() {
        let broken = Arc::new(FakeRetrieval { broken: true, ..FakeRetrieval::new(1) });
        let events = ask(&broken, &Arc::new(FakeLlm::default()), "Vue 2 filters").await;
        assert_eq!(events, [AskEvent::Error { message: "The search failed. Try again in a moment.".into() }]);
    }
}
