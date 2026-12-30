//! The API's contract with the web app. Mirrors `libs/shared/types/src/lib/types.ts`.

use serde::{Deserialize, Serialize};

use crate::Framework;

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AskRequest {
    pub question: String,
    /// Overrides detection from the question (e.g. from a framework picker or package.json).
    pub framework: Option<Framework>,
    pub version: Option<String>,
    /// Compare mode: a second version of the same framework.
    pub compare_version: Option<String>,
}

impl AskRequest {
    pub fn question(question: &str) -> Self {
        Self { question: question.to_owned(), ..Self::default() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ScopeSource {
    Request,
    Question,
    Latest,
    None,
}

/// What the question was scoped to, and how that was decided.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedScope {
    pub framework: Option<Framework>,
    /// Version the user asked for, if any ("2.6").
    pub requested_version: Option<String>,
    /// Indexed docs version actually searched ("2"), or `None` when searching the latest of every
    /// framework.
    pub version: Option<String>,
    pub source: ScopeSource,
    /// Human-readable caveat, e.g. when the requested version is older than anything indexed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Citation {
    /// 1-based number the answer refers to as [n].
    pub n: usize,
    pub framework: Framework,
    /// The docs version the URL points to.
    pub version: String,
    /// Versions this exact text appears in.
    pub first_version: String,
    pub last_version: String,
    pub url: String,
    pub page_title: String,
    pub section: String,
    pub snippet: String,
}

/// "Since when?" mode: every indexed version from `oldest` to the scope's version was searched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HistoryScope {
    /// Oldest version whose docs mention the subject, or `None` when nothing was found.
    pub earliest: Option<String>,
    pub oldest: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase", rename_all_fields = "camelCase")]
pub enum AskEvent {
    Scope {
        scope: ResolvedScope,
        /// Set in compare mode: answers explain the change from `scope` to `compare`.
        #[serde(skip_serializing_if = "Option::is_none")]
        compare: Option<ResolvedScope>,
        /// Set in "since when?" mode.
        #[serde(skip_serializing_if = "Option::is_none")]
        history: Option<HistoryScope>,
    },
    Citations {
        citations: Vec<Citation>,
    },
    Token {
        text: String,
    },
    Done {
        model: String,
        elapsed_ms: u64,
    },
    Error {
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexedVersion {
    pub framework: Framework,
    pub version: String,
    #[serde(skip)]
    pub version_num: i32,
    pub docs_base_url: String,
    pub chunk_count: i32,
    pub ingested_at: String,
}
