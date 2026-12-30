//! What the API, the ingestion CLI and the evals share: framework and version detection, the
//! retriever, the embedder, the LLM providers and the prompts.

pub mod config;
pub mod db;
pub mod detect;
pub mod embed;
pub mod frameworks;
pub mod history;
pub mod js;
pub mod llm;
pub mod migrate;
pub mod notices;
pub mod prompt;
pub mod retriever;
pub mod scope;
pub mod types;
pub mod version;

pub use frameworks::Framework;
