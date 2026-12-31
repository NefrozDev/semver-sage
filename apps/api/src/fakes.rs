//! A docs index and an LLM without Postgres or a model.

use std::sync::Mutex;

use futures::{FutureExt, StreamExt, future::BoxFuture, stream};
use semver_sage_core::{
    Framework,
    llm::{ChatMessage, LlmProvider, TokenStream},
    retriever::HistoryResult,
    scope::SearchScope,
    types::{Citation, IndexedVersion},
    version::version_to_num,
};

use crate::answer::Retrieval;

pub fn indexed(version: &str) -> IndexedVersion {
    IndexedVersion {
        framework: Framework::Vue,
        version: version.into(),
        version_num: version_to_num(version).unwrap(),
        docs_base_url: String::new(),
        chunk_count: 1,
        ingested_at: String::new(),
    }
}

pub fn citation(version: &str, n: usize) -> Citation {
    Citation {
        n,
        framework: Framework::Vue,
        version: version.into(),
        first_version: version.into(),
        last_version: version.into(),
        url: format!("https://v{version}.test/{n}"),
        page_title: "Page".into(),
        section: format!("Section {n}"),
        snippet: format!("Docs text {version}.{n}"),
    }
}

/// Finds `hits` citations in whatever version is searched.
pub struct FakeRetrieval {
    pub versions: Vec<IndexedVersion>,
    pub hits: usize,
    pub history: Option<HistoryResult>,
    pub broken: bool,
    /// (question, version, number of results)
    pub searches: Mutex<Vec<(String, Option<String>, i64)>>,
    /// (topics, version)
    pub history_searches: Mutex<Vec<(Vec<String>, Option<i32>)>>,
}

impl FakeRetrieval {
    pub fn new(hits: usize) -> Self {
        Self {
            versions: vec![indexed("2"), indexed("3")],
            hits,
            history: None,
            broken: false,
            searches: Mutex::default(),
            history_searches: Mutex::default(),
        }
    }
}

impl Retrieval for FakeRetrieval {
    fn indexed_versions(&self) -> BoxFuture<'_, anyhow::Result<Vec<IndexedVersion>>> {
        async { Ok(self.versions.clone()) }.boxed()
    }

    fn search<'a>(
        &'a self,
        question: &'a str,
        scope: &'a SearchScope,
        top_k: i64,
    ) -> BoxFuture<'a, anyhow::Result<Vec<Citation>>> {
        async move {
            anyhow::ensure!(!self.broken, "password authentication failed for user \"sage\"");
            let version = scope.public.version.clone();
            self.searches.lock().unwrap().push((question.to_owned(), version.clone(), top_k));
            Ok((1..=self.hits).map(|n| citation(version.as_deref().unwrap_or("?"), n)).collect())
        }
        .boxed()
    }

    fn search_history<'a>(
        &'a self,
        _question: &'a str,
        topics: &'a [String],
        scope: &'a SearchScope,
    ) -> BoxFuture<'a, anyhow::Result<Option<HistoryResult>>> {
        async move {
            self.history_searches.lock().unwrap().push((topics.to_vec(), scope.version_num));
            Ok(self.history.clone())
        }
        .boxed()
    }
}

/// Says `tokens`, then fails if there is an `error`.
#[derive(Default)]
pub struct FakeLlm {
    pub tokens: Vec<&'static str>,
    pub error: Option<&'static str>,
    pub calls: Mutex<Vec<Vec<ChatMessage>>>,
}

impl FakeLlm {
    pub fn saying(tokens: &[&'static str]) -> Self {
        Self { tokens: tokens.to_vec(), ..Self::default() }
    }

    pub fn failing(error: &'static str) -> Self {
        Self { error: Some(error), ..Self::default() }
    }
}

impl LlmProvider for FakeLlm {
    fn name(&self) -> String {
        "fake/llm".into()
    }

    fn stream(&self, messages: Vec<ChatMessage>) -> TokenStream {
        self.calls.lock().unwrap().push(messages);
        let tokens: Vec<_> = self.tokens.iter().map(|token| Ok((*token).to_owned())).collect();
        stream::iter(tokens.into_iter().chain(self.error.map(|error| Err(anyhow::anyhow!(error))))).boxed()
    }
}
