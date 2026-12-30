use std::{collections::BTreeMap, sync::Arc};

use futures::future::BoxFuture;
use sqlx::PgPool;
use time::{OffsetDateTime, macros::format_description};

use crate::{
    Framework,
    db::to_vector_literal,
    embed::Embedder,
    history::{
        EvidenceLevel, HistoryHit, is_api_name, is_evidence, relevant_hits, select_history, subject_like_patterns,
        subject_pattern,
    },
    scope::SearchScope,
    types::{Citation, HistoryScope, IndexedVersion},
};

/// A base URL holding this placeholder links to the chunk's source file instead of appending its URL
/// path: docs cited on GitHub for old versions keep the site's URL path, so their chunks still
/// dedupe with the versions cited on the docs site (NestJS 6-11 on GitHub, 12 on docs.nestjs.com).
pub const SOURCE_PLACEHOLDER: &str = "{source}";

pub const DEFAULT_TOP_K: i64 = 6;
/// Vector hits considered for a "since when?" question, across every version.
const HISTORY_CANDIDATES: i64 = 60;
/// Pages whose older versions are searched literally for the subject.
const HISTORY_PAGES: usize = 5;

pub fn citation_url(base: &str, url_path: &str, source_path: &str, anchor: Option<&str>) -> String {
    let page = if base.contains(SOURCE_PLACEHOLDER) {
        base.replacen(SOURCE_PLACEHOLDER, source_path, 1)
    } else {
        format!("{base}{url_path}")
    };
    match anchor {
        Some(anchor) if !anchor.is_empty() => format!("{page}#{anchor}"),
        _ => page,
    }
}

/// Turns a question into a vector. A trait so tests can do without the model.
pub trait QueryEmbedder: Send + Sync {
    fn embed_query<'a>(&'a self, text: &'a str) -> BoxFuture<'a, anyhow::Result<Vec<f32>>>;
}

impl QueryEmbedder for Embedder {
    fn embed_query<'a>(&'a self, text: &'a str) -> BoxFuture<'a, anyhow::Result<Vec<f32>>> {
        Box::pin(self.embed_query(text))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct HistoryResult {
    pub citations: Vec<Citation>,
    pub range: HistoryScope,
}

/// Vector search restricted to the asked framework + version. Full-text search (fused with RRF) and
/// a cross-encoder reranker were measured and dropped: on the golden set they matched vector search
/// alone while adding ~6 s per question (evals/results/hybrid-rerank-ablation.md).
#[derive(Clone)]
pub struct Retriever {
    pool: PgPool,
    embedder: Arc<dyn QueryEmbedder>,
}

#[derive(sqlx::FromRow)]
struct ChunkRow {
    framework: String,
    page_title: String,
    section: String,
    anchor: Option<String>,
    content: String,
    url_path: String,
    source_path: String,
    version: String,
    docs_base_url: String,
    first_version: String,
    last_version: String,
}

fn to_citations(rows: Vec<ChunkRow>) -> anyhow::Result<Vec<Citation>> {
    rows.into_iter()
        .zip(1..)
        .map(|(c, n)| {
            Ok(Citation {
                n,
                framework: c.framework.parse()?,
                url: citation_url(&c.docs_base_url, &c.url_path, &c.source_path, c.anchor.as_deref()),
                version: c.version,
                first_version: c.first_version,
                last_version: c.last_version,
                page_title: c.page_title,
                section: c.section,
                snippet: c.content,
            })
        })
        .collect()
}

/// Selects a scope's chunks, closest first. `$scope` lists its (framework, version) pairs.
macro_rules! scoped_search {
    ($scope:literal) => {
        concat!(
            "WITH scope AS (",
            $scope,
            ") SELECT c.framework, c.page_title, c.section, c.anchor, c.content, c.url_path, c.source_path,
                      dv.version, dv.docs_base_url, fv.version AS first_version, lv.version AS last_version
                 FROM chunks c
                 JOIN scope s ON s.framework = c.framework AND c.first_version_num <= s.v AND c.last_version_num >= s.v
                 JOIN doc_versions dv ON dv.framework = c.framework AND dv.version_num = s.v
                 JOIN doc_versions fv ON fv.framework = c.framework AND fv.version_num = c.first_version_num
                 JOIN doc_versions lv ON lv.framework = c.framework AND lv.version_num = c.last_version_num
                ORDER BY c.embedding <=> $1::vector
                LIMIT $2"
        )
    };
}

macro_rules! hits {
    ($rest:literal) => {
        concat!(
            "SELECT c.id, 1 - (c.embedding <=> $1::vector) AS sim, c.first_version_num, c.last_version_num,
                    c.url_path, c.source_path, c.page_title, c.section, c.anchor, c.content
               FROM chunks c ",
            $rest
        )
    };
}

impl Retriever {
    pub fn new(pool: PgPool, embedder: Arc<dyn QueryEmbedder>) -> Self {
        Self { pool, embedder }
    }

    pub async fn indexed_versions(&self) -> anyhow::Result<Vec<IndexedVersion>> {
        let rows: Vec<(String, String, i32, String, i32, OffsetDateTime)> = sqlx::query_as(
            "SELECT framework, version, version_num, docs_base_url, chunk_count, ingested_at
               FROM doc_versions ORDER BY framework, version_num",
        )
        .fetch_all(&self.pool)
        .await?;
        // As JavaScript prints dates: UTC, milliseconds.
        let format = format_description!("[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]Z");
        rows.into_iter()
            .map(|(framework, version, version_num, docs_base_url, chunk_count, ingested_at)| {
                Ok(IndexedVersion {
                    framework: framework.parse()?,
                    version,
                    version_num,
                    docs_base_url,
                    chunk_count,
                    ingested_at: ingested_at.to_offset(time::UtcOffset::UTC).format(format)?,
                })
            })
            .collect()
    }

    async fn embed(&self, question: &str) -> anyhow::Result<String> {
        Ok(to_vector_literal(&self.embedder.embed_query(question).await?))
    }

    /// The chunks of the scope closest to the question: one (framework, version) pair, or the latest
    /// version of every framework.
    pub async fn search(&self, question: &str, scope: &SearchScope, top_k: i64) -> anyhow::Result<Vec<Citation>> {
        let rows = match (scope.public.framework, scope.version_num) {
            (Some(_), None) => return Ok(vec![]),
            (Some(framework), Some(version)) => {
                sqlx::query_as(scoped_search!("SELECT $3::text AS framework, $4::int AS v"))
                    .bind(self.embed(question).await?)
                    .bind(top_k)
                    .bind(framework.id())
                    .bind(version)
                    .fetch_all(&self.pool)
                    .await?
            }
            (None, _) => {
                sqlx::query_as(scoped_search!(
                    "SELECT framework, max(version_num) AS v FROM doc_versions GROUP BY framework"
                ))
                .bind(self.embed(question).await?)
                .bind(top_k)
                .fetch_all(&self.pool)
                .await?
            }
        };
        to_citations(rows)
    }

    /// Every chunk of every version: the evals' baseline, to show what the version filter brings.
    /// Hits cite the newest version their text appears in.
    pub async fn search_unfiltered(&self, question: &str, top_k: i64) -> anyhow::Result<Vec<Citation>> {
        let rows = sqlx::query_as(
            "SELECT c.framework, c.page_title, c.section, c.anchor, c.content, c.url_path, c.source_path,
                    lv.version, lv.docs_base_url, fv.version AS first_version, lv.version AS last_version
               FROM chunks c
               JOIN doc_versions fv ON fv.framework = c.framework AND fv.version_num = c.first_version_num
               JOIN doc_versions lv ON lv.framework = c.framework AND lv.version_num = c.last_version_num
              ORDER BY c.embedding <=> $1::vector
              LIMIT $2",
        )
        .bind(self.embed(question).await?)
        .bind(top_k)
        .fetch_all(&self.pool)
        .await?;
        to_citations(rows)
    }

    /// "Since when?" search: every indexed version of the framework up to the scope's version.
    /// Returns the oldest evidence of the question's subject plus the closest hits, oldest first.
    /// `topics` are the subjects to try, most specific first (`since_topics`).
    pub async fn search_history(
        &self,
        question: &str,
        topics: &[String],
        scope: &SearchScope,
    ) -> anyhow::Result<Option<HistoryResult>> {
        let (Some(framework), Some(up_to)) = (scope.public.framework, scope.version_num) else { return Ok(None) };
        let versions: Vec<(i32, String, String)> = sqlx::query_as(
            "SELECT version_num, version, docs_base_url
               FROM doc_versions WHERE framework = $1 AND version_num <= $2 ORDER BY version_num",
        )
        .bind(framework.id())
        .bind(up_to)
        .fetch_all(&self.pool)
        .await?;
        let Some((_, oldest, _)) = versions.first() else { return Ok(None) };
        let oldest = oldest.clone();
        let by_num: BTreeMap<i32, (String, String)> =
            versions.into_iter().map(|(num, version, base)| (num, (version, base))).collect();

        let embedding = self.embed(question).await?;
        let candidates: Vec<HistoryHit> = sqlx::query_as(hits!(
            "WHERE c.framework = $2 AND c.first_version_num <= $3 ORDER BY c.embedding <=> $1::vector LIMIT $4"
        ))
        .bind(&embedding)
        .bind(framework.id())
        .bind(up_to)
        .bind(HISTORY_CANDIDATES)
        .fetch_all(&self.pool)
        .await?;

        let mut topic = topics.first().map_or(question, String::as_str);
        let mut found = relevant_hits(&candidates, subject_pattern(topic).as_ref());
        for other in topics.iter().skip(1) {
            if found.1 != EvidenceLevel::Similar {
                break;
            }
            topic = other;
            found = relevant_hits(&candidates, subject_pattern(topic).as_ref());
        }
        let (relevant, level) = found;
        let older = self.older_evidence(&embedding, framework, topic, &relevant, level).await?;

        let selection = select_history(&relevant, &older, up_to);
        // A chunk's last version can be newer than the asked one: it is then not in `by_num`.
        let label = |num: i32| by_num.get(&num).map_or_else(|| num.to_string(), |(version, _)| version.clone());
        let citations = selection
            .picks
            .into_iter()
            .zip(1..)
            .map(|(pick, n)| {
                let base = by_num.get(&pick.cite_num).map_or("", |(_, base)| base.as_str());
                let hit = pick.hit;
                Citation {
                    n,
                    framework,
                    version: label(pick.cite_num),
                    first_version: label(hit.first_version_num),
                    last_version: label(hit.last_version_num),
                    url: citation_url(base, &hit.url_path, &hit.source_path, hit.anchor.as_deref()),
                    page_title: hit.page_title,
                    section: hit.section,
                    snippet: hit.content,
                }
            })
            .collect();
        Ok(Some(HistoryResult {
            citations,
            range: HistoryScope { earliest: selection.earliest_num.map(label), oldest },
        }))
    }

    /// Evidence older than the vector hits, found literally: older versions of the same pages word
    /// the subject differently enough to miss the vector top list (Node 16's "fetch" section), and an
    /// API name counts on any page (Next.js 9 documents getServerSideProps elsewhere than 13).
    async fn older_evidence(
        &self,
        embedding: &str,
        framework: Framework,
        topic: &str,
        relevant: &[HistoryHit],
        level: EvidenceLevel,
    ) -> anyhow::Result<Vec<HistoryHit>> {
        let likes = subject_like_patterns(topic);
        let (Some(subject), Some(earliest)) =
            (subject_pattern(topic), relevant.iter().map(|h| h.first_version_num).min())
        else {
            return Ok(vec![]);
        };
        if level == EvidenceLevel::Similar || likes.is_empty() {
            return Ok(vec![]);
        }
        let mut pages: Vec<String> = Vec::new();
        for hit in relevant {
            if pages.len() < HISTORY_PAGES && !pages.contains(&hit.url_path) {
                pages.push(hit.url_path.clone());
            }
        }
        let api_name = is_api_name(topic);
        let rows: Vec<HistoryHit> = sqlx::query_as(hits!(
            "WHERE c.framework = $2 AND c.first_version_num < $3 AND ($6 OR c.url_path = ANY($4::text[]))
               AND (c.page_title || ' ' || c.section || ' ' || c.content) ILIKE ALL($5::text[])
             ORDER BY c.first_version_num, c.embedding <=> $1::vector LIMIT 20"
        ))
        .bind(embedding)
        .bind(framework.id())
        .bind(earliest)
        .bind(&pages)
        .bind(&likes)
        .bind(api_name)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter(|hit| {
                let level = if pages.contains(&hit.url_path) || !api_name { level } else { EvidenceLevel::Text };
                is_evidence(hit, Some(&subject), level)
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::citation_url;

    #[test]
    fn appends_the_url_path_and_anchor_or_links_the_source_file() {
        assert_eq!(
            citation_url("https://docs.nestjs.com/", "interceptors", "content/interceptors.md", Some("basics")),
            "https://docs.nestjs.com/interceptors#basics"
        );
        assert_eq!(
            citation_url("https://github.com/x/blob/11.0.0/{source}", "interceptors", "content/interceptors.md", None),
            "https://github.com/x/blob/11.0.0/content/interceptors.md"
        );
    }
}
