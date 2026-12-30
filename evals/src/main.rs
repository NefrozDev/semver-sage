//! Measures the search on golden questions, against the local index.

mod judge;
mod metrics;
mod retrieval;
mod since;

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
};

use anyhow::Context;
use clap::{Args, Parser, Subcommand};
use semver_sage_core::{
    Framework, config::ServerConfig, db::create_pool, embed::Embedder, retriever::Retriever, types::IndexedVersion,
};
use serde::{Deserialize, de::DeserializeOwned};
use sqlx::PgPool;

#[derive(Parser)]
#[command(name = "evals", arg_required_else_help = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Does the search find the right page, in the right version?
    Retrieval(retrieval::Options),
    /// Does the history search name the oldest version covering a subject?
    Since(Common),
}

#[derive(Args)]
struct Common {
    /// Frameworks to evaluate, comma-separated (default: every indexed one)
    #[arg(long, value_delimiter = ',')]
    frameworks: Vec<Framework>,
    /// Where the reports go
    #[arg(long, default_value = "evals/results")]
    out: PathBuf,
    /// Fail below evals/baseline.json
    #[arg(long)]
    assert: bool,
}

#[derive(Deserialize)]
struct Baseline {
    tolerance: f64,
    frameworks: BTreeMap<Framework, RetrievalBaseline>,
    since: BTreeMap<Framework, f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RetrievalBaseline {
    hit5: f64,
    reciprocal_rank: f64,
}

impl Baseline {
    fn load() -> anyhow::Result<Self> {
        read_json(Path::new("evals/baseline.json"))
    }
}

/// What both evals run against.
struct Index {
    config: ServerConfig,
    pool: PgPool,
    retriever: Retriever,
    versions: Vec<IndexedVersion>,
    /// The frameworks asked for, or every indexed one.
    frameworks: Vec<Framework>,
}

impl Index {
    async fn open(asked: &[Framework]) -> anyhow::Result<Self> {
        let config = ServerConfig::from_env();
        let pool = create_pool(&config.database_url)?;
        let embedder = Arc::new(Embedder::new(&config.embedding_model, &config.model_cache_dir));
        let retriever = Retriever::new(pool.clone(), embedder);
        let versions = retriever.indexed_versions().await?;
        let mut indexed: Vec<Framework> = versions.iter().map(|version| version.framework).collect();
        indexed.dedup();
        let missing: Vec<&str> = asked.iter().filter(|f| !indexed.contains(f)).map(|f| f.id()).collect();
        anyhow::ensure!(missing.is_empty(), "Not indexed: {}. Ingest them first.", missing.join(", "));
        let frameworks = if asked.is_empty() { indexed } else { asked.to_vec() };
        anyhow::ensure!(!frameworks.is_empty(), "No docs are indexed yet. Run `npm run ingest:vue` first.");
        Ok(Self { config, pool, retriever, versions, frameworks })
    }

    fn names(&self) -> String {
        self.frameworks.iter().map(|f| f.id()).collect::<Vec<_>>().join(", ")
    }
}

fn read_json<T: DeserializeOwned>(path: &Path) -> anyhow::Result<T> {
    let text = fs::read_to_string(path).with_context(|| format!("Can't read {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("{} is not what is expected", path.display()))
}

/// Every question of a folder's JSON files, in the order of their names.
fn load_questions<T: DeserializeOwned>(dir: &str) -> anyhow::Result<Vec<T>> {
    let mut files: Vec<PathBuf> =
        fs::read_dir(dir)?.map(|entry| Ok(entry?.path())).collect::<std::io::Result<_>>()?;
    files.retain(|path| path.extension().is_some_and(|extension| extension == "json"));
    files.sort();
    let questions = files.iter().map(|path| read_json(path)).collect::<anyhow::Result<Vec<Vec<T>>>>()?;
    Ok(questions.into_iter().flatten().collect())
}

fn percent(ratio: f64) -> String {
    format!("{:.1}%", ratio * 100.0)
}

fn bullets(lines: &[String]) -> String {
    if lines.is_empty() { "_None._".to_owned() } else { lines.join("\n") }
}

fn write_report(dir: &Path, name: &str, content: &str) -> anyhow::Result<()> {
    fs::create_dir_all(dir)?;
    let path = dir.join(name);
    fs::write(&path, content).with_context(|| format!("Can't write {}", path.display()))
}

/// Prints what regressed, if anything did.
fn verdict(what: &str, failures: &[String]) -> ExitCode {
    if failures.is_empty() {
        println!("{what} is at or above baseline");
        ExitCode::SUCCESS
    } else {
        eprintln!("{what} regressed:\n{}", failures.join("\n"));
        ExitCode::FAILURE
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<ExitCode> {
    match Cli::parse().command {
        Command::Retrieval(options) => retrieval::run(options).await,
        Command::Since(options) => since::run(options).await,
    }
}
