use std::{fmt::Display, io::IsTerminal};

use anyhow::bail;
use clap::{Parser, Subcommand};
use semver_sage_core::{Framework, config::ServerConfig, db::create_pool, embed::Embedder, migrate::run_migrations};
use semver_sage_ingestion::{
    ingest::{GitDocs, finish_rebuild, ingest_version, reset_framework, start_rebuild},
    sources::{VersionSource, versions},
};
use sqlx::PgPool;

/// Builds the documentation index.
#[derive(Parser)]
#[command(name = "ingestion", arg_required_else_help = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Apply db/migrations
    Migrate,
    /// Ingest every release the docs source lists (or one); already-ingested versions are skipped
    Ingest {
        /// A framework, or "all"
        #[arg(value_parser = parse_target)]
        target: Target,
        #[arg(long)]
        version: Option<String>,
    },
    /// Re-ingest every version in order (to add older or in-between versions), reusing embeddings
    Rebuild { framework: Framework },
    /// List the versions that would be ingested
    Versions { framework: Framework },
    /// Delete a framework's chunks and versions
    Reset { framework: Framework },
    /// Show what is indexed
    Status,
}

#[derive(Clone)]
struct Target(Vec<Framework>);

fn parse_target(value: &str) -> Result<Target, String> {
    if value == "all" {
        return Ok(Target(Framework::ALL.to_vec()));
    }
    value
        .parse()
        .map(|framework| Target(vec![framework]))
        .map_err(|err: <Framework as std::str::FromStr>::Err| err.to_string())
}

/// Prints rows as aligned columns under their headers.
fn print_table<const N: usize>(headers: [&str; N], rows: &[[String; N]]) {
    let widths: [usize; N] = std::array::from_fn(|i| {
        rows.iter().map(|row| row[i].chars().count()).chain([headers[i].len()]).max().unwrap_or(0)
    });
    let print = |cells: [&dyn Display; N]| {
        let line: Vec<String> =
            cells.iter().zip(widths).map(|(cell, width)| format!("{:<width$}", cell.to_string())).collect();
        println!("{}", line.join("  ").trim_end());
    };
    print(headers.each_ref().map(|h| h as &dyn Display));
    for row in rows {
        print(row.each_ref().map(|cell| cell as &dyn Display));
    }
}

struct Ingestion {
    config: ServerConfig,
    pool: PgPool,
}

impl Ingestion {
    fn versions(&self, framework: Framework) -> anyhow::Result<Vec<VersionSource>> {
        versions(framework, &self.config.repo_cache_dir)
    }

    fn embedder(&self) -> Embedder {
        Embedder::new(&self.config.embedding_model, &self.config.model_cache_dir)
    }

    async fn ingest(
        &self,
        embedder: &Embedder,
        framework: Framework,
        versions: &[VersionSource],
    ) -> anyhow::Result<()> {
        let docs = GitDocs { framework, cache_dir: self.config.repo_cache_dir.clone() };
        for source in versions {
            ingest_version(&self.pool, embedder, &docs, source).await?;
        }
        Ok(())
    }

    async fn status(&self) -> anyhow::Result<()> {
        type Version = (String, String, i32, String, String, String);
        let versions: Vec<Version> = sqlx::query_as(
            "SELECT framework, version, chunk_count, source_ref, left(source_commit, 7),
                    to_char(ingested_at, 'YYYY-MM-DD HH24:MI')
               FROM doc_versions ORDER BY framework, version_num",
        )
        .fetch_all(&self.pool)
        .await?;
        let rows: Vec<_> = versions.into_iter().map(|(f, v, n, r, c, at)| [f, v, n.to_string(), r, c, at]).collect();
        print_table(["framework", "version", "chunks", "ref", "commit", "ingested"], &rows);

        let totals: Vec<(String, i64)> =
            sqlx::query_as("SELECT framework, count(*) FROM chunks GROUP BY framework ORDER BY 1")
                .fetch_all(&self.pool)
                .await?;
        println!();
        print_table(
            ["framework", "stored rows"],
            &totals.into_iter().map(|(f, n)| [f, n.to_string()]).collect::<Vec<_>>(),
        );
        Ok(())
    }

    async fn run(&self, command: Command) -> anyhow::Result<()> {
        match command {
            Command::Migrate => match run_migrations(&self.pool).await?.len() {
                0 => println!("Database is up to date"),
                count => println!("Applied {count} migration(s)"),
            },
            Command::Ingest { target, version } => {
                let embedder = self.embedder();
                for framework in target.0 {
                    let mut versions = self.versions(framework)?;
                    if let Some(version) = &version {
                        versions.retain(|v| v.version == *version);
                        if versions.is_empty() {
                            bail!("{} has no version \"{version}\"", framework.id());
                        }
                    }
                    self.ingest(&embedder, framework, &versions).await?;
                }
            }
            Command::Rebuild { framework } => {
                let versions = self.versions(framework)?;
                let parked = start_rebuild(&self.pool, framework).await?;
                println!(
                    "{}: parked {parked} embeddings, re-ingesting {} versions in order",
                    framework.id(),
                    versions.len()
                );
                self.ingest(&self.embedder(), framework, &versions).await?;
                finish_rebuild(&self.pool, framework).await?;
            }
            Command::Versions { framework } => {
                let rows: Vec<_> = self
                    .versions(framework)?
                    .into_iter()
                    .map(|v| [v.version, v.repo, v.reference, v.paths.join(" "), v.docs_base_url])
                    .collect();
                print_table(["version", "repo", "ref", "paths", "docs"], &rows);
            }
            Command::Reset { framework } => {
                reset_framework(&self.pool, framework).await?;
                println!("Removed all {} chunks", framework.id());
            }
            Command::Status => self.status().await?,
        }
        Ok(())
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let command = Cli::parse().command;
    let config = ServerConfig::from_env();
    tracing_subscriber::fmt()
        .with_ansi(std::io::stdout().is_terminal())
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let pool = create_pool(&config.database_url)?;
    Ingestion { config, pool }.run(command).await
}
