use std::{
    collections::{HashMap, HashSet},
    future::Future,
    path::PathBuf,
};

use anyhow::{Context, bail};
use semver_sage_core::{
    Framework,
    db::to_vector_literal,
    embed::Embedder,
    js::utf16_len,
    version::{num_to_version, version_to_num},
};
use sqlx::PgPool;

use crate::{
    chunker::chunk_hash,
    git::checkout_docs,
    sources::{SourcePage, VersionSource, load_pages},
};

/// Batches are part of a vector's identity: the quantized model scales a batch as a whole.
const EMBED_BATCH: usize = 32;
const INSERT_BATCH: usize = 200;

struct NewChunk {
    hash: String,
    source_path: String,
    url_path: String,
    page_title: String,
    section: String,
    anchor: Option<String>,
    content: String,
}

impl NewChunk {
    fn embedding_input(&self) -> String {
        if self.section == self.page_title {
            format!("{}\n\n{}", self.page_title, self.content)
        } else {
            format!("{} > {}\n\n{}", self.page_title, self.section, self.content)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IngestStats {
    pub pages: usize,
    pub chunks: usize,
    pub extended: usize,
    pub inserted: usize,
    pub embedded: usize,
}

/// Turns texts into vectors. A trait so tests need no model.
pub trait DocumentEmbedder {
    fn embed_documents(&self, texts: Vec<String>) -> impl Future<Output = anyhow::Result<Vec<Vec<f32>>>>;
}

impl DocumentEmbedder for Embedder {
    fn embed_documents(&self, texts: Vec<String>) -> impl Future<Output = anyhow::Result<Vec<Vec<f32>>>> {
        Embedder::embed_documents(self, texts)
    }
}

/// A docs version as fetched: its commit and its pages.
pub struct Docs {
    pub commit: String,
    pub pages: Vec<SourcePage>,
}

/// Fetches a version's docs. A trait so tests need no git.
pub trait DocsSource {
    fn framework(&self) -> Framework;
    fn fetch(&self, source: &VersionSource) -> anyhow::Result<Docs>;
}

/// Docs from a sparse checkout of the framework's repo.
pub struct GitDocs {
    pub framework: Framework,
    pub cache_dir: PathBuf,
}

impl DocsSource for GitDocs {
    fn framework(&self) -> Framework {
        self.framework
    }

    fn fetch(&self, source: &VersionSource) -> anyhow::Result<Docs> {
        let (dir, commit) = checkout_docs(&self.cache_dir, &source.repo, &source.reference, &source.paths)?;
        Ok(Docs { commit, pages: load_pages(self.framework, &dir, source)? })
    }
}

/// Chunks by content hash, in reading order. The last of several identical chunks is the one kept, at
/// the first one's place.
fn unique_chunks(pages: Vec<SourcePage>) -> Vec<NewChunk> {
    let mut chunks: Vec<NewChunk> = Vec::new();
    let mut places: HashMap<String, usize> = HashMap::new();
    for page in pages {
        for chunk in page.chunks {
            let hash = chunk_hash(&page.url_path, &chunk);
            let new = NewChunk {
                hash: hash.clone(),
                source_path: page.source_path.clone(),
                url_path: page.url_path.clone(),
                page_title: chunk.page_title,
                section: chunk.section,
                anchor: chunk.anchor,
                content: chunk.text,
            };
            match places.get(&hash) {
                Some(place) => chunks[*place] = new,
                None => {
                    places.insert(hash, chunks.len());
                    chunks.push(new);
                }
            }
        }
    }
    chunks
}

/// Ingests one docs version; `None` when it already was. Versions must be ingested in ascending order
/// per framework: a chunk whose hash is live in the previous version gets its range extended instead
/// of being inserted again.
pub async fn ingest_version(
    pool: &PgPool,
    embedder: &impl DocumentEmbedder,
    docs: &impl DocsSource,
    source: &VersionSource,
) -> anyhow::Result<Option<IngestStats>> {
    let framework = docs.framework().id();
    let label = format!("{framework}@{}", source.version);
    let version_num = version_to_num(&source.version).with_context(|| format!("{label}: not a version"))?;

    let ingested: Vec<i32> = sqlx::query_scalar("SELECT version_num FROM doc_versions WHERE framework = $1")
        .bind(framework)
        .fetch_all(pool)
        .await?;
    if ingested.contains(&version_num) {
        println!("{label}: already ingested, skipping");
        return Ok(None);
    }
    let previous = ingested.into_iter().max();
    if let Some(previous) = previous.filter(|previous| version_num < *previous) {
        bail!(
            "{label}: {framework}@{} is already ingested. Versions must be ingested in ascending order; \
             run \"rebuild {framework}\" to re-ingest every version in order.",
            num_to_version(previous)
        );
    }

    println!("{label}: checking out {}@{}", source.repo, source.reference);
    // Blocking the thread is fine: ingestion does one thing at a time.
    let Docs { commit, pages } = docs.fetch(source)?;
    let page_count = pages.len();
    let chunks = unique_chunks(pages);
    let chunk_count = chunks.len();
    let short_commit: String = commit.chars().take(7).collect();
    println!("{label}: {page_count} pages, {chunk_count} chunks (commit {short_commit})");

    // Unchanged since the previous version -> extend the existing row's range.
    let hashes: Vec<&str> = chunks.iter().map(|c| c.hash.as_str()).collect();
    let live: Vec<(i64, String)> = match previous {
        None => vec![],
        Some(previous) => {
            sqlx::query_as(
                "SELECT id, hash FROM chunks WHERE framework = $1 AND last_version_num = $2 AND hash = ANY($3)",
            )
            .bind(framework)
            .bind(previous)
            .bind(&hashes)
            .fetch_all(pool)
            .await?
        }
    };
    let (extend_ids, live_hashes): (Vec<i64>, HashSet<String>) = live.into_iter().unzip();
    let to_insert: Vec<NewChunk> = chunks.into_iter().filter(|c| !live_hashes.contains(&c.hash)).collect();

    // Text seen before (an older, non-adjacent version, or parked by a rebuild): reuse its embedding.
    let known: Vec<(String, String)> = sqlx::query_as(
        "SELECT DISTINCT ON (hash) hash, embedding::text FROM (
           SELECT hash, embedding FROM chunks WHERE framework = $1 AND hash = ANY($2)
           UNION ALL
           SELECT hash, embedding FROM embedding_reuse WHERE framework = $1 AND hash = ANY($2)
         ) known",
    )
    .bind(framework)
    .bind(to_insert.iter().map(|c| c.hash.as_str()).collect::<Vec<_>>())
    .fetch_all(pool)
    .await?;
    let mut embeddings: HashMap<String, String> = known.into_iter().collect();

    // Batches are padded to their longest text: grouping similar lengths avoids wasted compute.
    let mut to_embed: Vec<(&str, String)> = to_insert
        .iter()
        .filter(|c| !embeddings.contains_key(&c.hash))
        .map(|c| (c.hash.as_str(), c.embedding_input()))
        .collect();
    to_embed.sort_by_key(|(_, text)| utf16_len(text));
    let embedded = to_embed.len();
    let mut done = 0;
    for batch in to_embed.chunks(EMBED_BATCH) {
        let vectors = embedder.embed_documents(batch.iter().map(|(_, text)| text.clone()).collect()).await?;
        anyhow::ensure!(vectors.len() == batch.len(), "{label}: the model skipped texts");
        for ((hash, _), vector) in batch.iter().zip(&vectors) {
            embeddings.insert((*hash).to_owned(), to_vector_literal(vector));
        }
        done += batch.len();
        println!("{label}: embedded {done}/{embedded}");
    }

    // Dropping `tx` before the commit (any `?` below) rolls everything back.
    let mut tx = pool.begin().await?;
    if !extend_ids.is_empty() {
        sqlx::query("UPDATE chunks SET last_version_num = $1 WHERE id = ANY($2)")
            .bind(version_num)
            .bind(&extend_ids)
            .execute(&mut *tx)
            .await?;
    }
    for batch in to_insert.chunks(INSERT_BATCH) {
        let column = |field: fn(&NewChunk) -> &str| batch.iter().map(field).collect::<Vec<_>>();
        sqlx::query(
            "INSERT INTO chunks (hash, framework, source_path, url_path, page_title, section, anchor,
                                 content, embedding, first_version_num, last_version_num)
             SELECT h, $1, sp, up, pt, s, a, c, e::vector, $2, $2
               FROM unnest($3::text[], $4::text[], $5::text[], $6::text[], $7::text[], $8::text[],
                           $9::text[], $10::text[]) AS t(h, sp, up, pt, s, a, c, e)",
        )
        .bind(framework)
        .bind(version_num)
        .bind(column(|c| &c.hash))
        .bind(column(|c| &c.source_path))
        .bind(column(|c| &c.url_path))
        .bind(column(|c| &c.page_title))
        .bind(column(|c| &c.section))
        .bind(batch.iter().map(|c| c.anchor.as_deref()).collect::<Vec<_>>())
        .bind(column(|c| &c.content))
        .bind(batch.iter().map(|c| embeddings.get(&c.hash).map(String::as_str)).collect::<Vec<_>>())
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "INSERT INTO doc_versions (framework, version_num, version, docs_base_url, source_repo,
                                   source_ref, source_commit, chunk_count)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(framework)
    .bind(version_num)
    .bind(&source.version)
    .bind(&source.docs_base_url)
    .bind(&source.repo)
    .bind(&source.reference)
    .bind(&commit)
    .bind(i32::try_from(chunk_count)?)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let stats = IngestStats {
        pages: page_count,
        chunks: chunk_count,
        extended: extend_ids.len(),
        inserted: to_insert.len(),
        embedded,
    };
    println!(
        "{label}: done. {} unchanged (range extended), {} new rows, {} embedded",
        stats.extended, stats.inserted, stats.embedded
    );
    Ok(Some(stats))
}

/// Deletes a framework's chunks and versions.
pub async fn reset_framework(pool: &PgPool, framework: Framework) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    clear(&mut tx, framework).await?;
    tx.commit().await?;
    Ok(())
}

async fn clear(connection: &mut sqlx::PgConnection, framework: Framework) -> sqlx::Result<()> {
    for sql in ["DELETE FROM chunks WHERE framework = $1", "DELETE FROM doc_versions WHERE framework = $1"] {
        sqlx::query(sql).bind(framework.id()).execute(&mut *connection).await?;
    }
    Ok(())
}

/// Starts a rebuild (needed to add versions older than, or between, what is indexed): parks the
/// framework's embeddings in embedding_reuse, then clears it. Safe to repeat if a rebuild failed.
pub async fn start_rebuild(pool: &PgPool, framework: Framework) -> anyhow::Result<u64> {
    let mut tx = pool.begin().await?;
    let parked = sqlx::query(
        "INSERT INTO embedding_reuse (framework, hash, embedding)
         SELECT DISTINCT ON (hash) framework, hash, embedding FROM chunks WHERE framework = $1
         ON CONFLICT DO NOTHING",
    )
    .bind(framework.id())
    .execute(&mut *tx)
    .await?
    .rows_affected();
    clear(&mut tx, framework).await?;
    tx.commit().await?;
    Ok(parked)
}

pub async fn finish_rebuild(pool: &PgPool, framework: Framework) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM embedding_reuse WHERE framework = $1").bind(framework.id()).execute(pool).await?;
    Ok(())
}
