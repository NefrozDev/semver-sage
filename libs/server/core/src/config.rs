use std::{env, path::PathBuf, sync::Once};

static LOAD_ENV: Once = Once::new();

/// Loads `.env` from the working directory once, if present. Real env vars win.
pub fn load_env() {
    LOAD_ENV.call_once(|| {
        // No .env file: defaults apply.
        let _ = dotenvy::from_filename(".env");
    });
}

/// An environment variable, or `fallback` when it is unset or blank.
pub fn env_or(name: &str, fallback: &str) -> String {
    env::var(name).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()).unwrap_or_else(|| fallback.to_owned())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmKind {
    Ollama,
    OpenAi,
}

#[derive(Clone)]
pub struct LlmConfig {
    pub kind: LlmKind,
    pub base_url: String,
    pub model: String,
    pub api_key: String,
}

#[derive(Clone)]
pub struct ServerConfig {
    pub database_url: String,
    pub embedding_model: String,
    pub model_cache_dir: PathBuf,
    pub repo_cache_dir: PathBuf,
    pub llm: LlmConfig,
}

impl ServerConfig {
    pub fn from_env() -> Self {
        load_env();
        let (kind, base_url, model) = if env_or("LLM_PROVIDER", "ollama") == "openai" {
            (LlmKind::OpenAi, "https://api.groq.com/openai/v1", "llama-3.1-8b-instant")
        } else {
            (LlmKind::Ollama, "http://localhost:11434", "llama3.2:3b")
        };
        Self {
            database_url: env_or("DATABASE_URL", "postgres://sage:sage@localhost:5432/semver_sage"),
            embedding_model: env_or("EMBEDDING_MODEL", "Xenova/bge-small-en-v1.5"),
            model_cache_dir: env_or("MODEL_CACHE_DIR", ".cache/models").into(),
            repo_cache_dir: env_or("REPO_CACHE_DIR", ".cache/repos").into(),
            llm: LlmConfig {
                kind,
                base_url: env_or("LLM_BASE_URL", base_url),
                model: env_or("LLM_MODEL", model),
                api_key: env_or("LLM_API_KEY", ""),
            },
        }
    }
}
