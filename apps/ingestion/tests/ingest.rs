//! Ingestion, rebuild and search against a real Postgres (`npm run db:up`), without git or a model.
#![allow(clippy::unwrap_used)]

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use futures::future::BoxFuture;
use semver_sage_core::{
    Framework,
    config::env_or,
    db::create_pool,
    embed::EMBEDDING_DIM,
    migrate::run_migrations,
    retriever::{QueryEmbedder, Retriever},
    scope::SearchScope,
    types::{ResolvedScope, ScopeSource},
    version::version_to_num,
};
use semver_sage_ingestion::{
    chunker::PageChunk,
    ingest::{Docs, DocsSource, DocumentEmbedder, IngestStats, finish_rebuild, ingest_version, start_rebuild},
    sources::{SourcePage, VersionSource},
};
use sqlx::{AssertSqlSafe, PgPool};
use tokio::sync::{MutexGuard, OnceCell};

// Three versions of a tiny "framework":
//   v1: install + filters (old text)
//   v2: install unchanged, filters rewritten, composables added
//   v3: install removed, filters back to the v1 text, composables unchanged
const INSTALL: &str = "Install the package with npm install and import it in your main entry file.";
const FILTERS_V1: &str = "Register a global filter with Vue.filter and use it in mustache interpolations.";
const FILTERS_V2: &str = "Filters were removed; use computed properties or methods to format values instead.";
const COMPOSABLES: &str = "Extract reusable stateful logic into composables built on ref and computed functions.";

/// A docs page with a single chunk; no section: the page intro.
fn page(url_path: &str, title: &str, section: Option<&str>, text: &str) -> SourcePage {
    SourcePage {
        source_path: format!("docs/{url_path}.md"),
        url_path: url_path.to_owned(),
        chunks: vec![PageChunk {
            page_title: title.to_owned(),
            section: section.unwrap_or(title).to_owned(),
            anchor: section.map(str::to_lowercase),
            text: text.to_owned(),
        }],
    }
}

fn pages(version: &str) -> Vec<SourcePage> {
    let install = page("guide/install", "Installation", None, INSTALL);
    let filters = |text| page("guide/filters", "Filters", Some("Usage"), text);
    let composables = page("guide/composables", "Composables", None, COMPOSABLES);
    match version {
        "1" => vec![install, filters(FILTERS_V1)],
        "2" => vec![install, filters(FILTERS_V2), composables],
        _ => vec![filters(FILTERS_V1), composables],
    }
}

struct FakeDocs;

impl DocsSource for FakeDocs {
    fn framework(&self) -> Framework {
        Framework::Vue
    }

    fn fetch(&self, source: &VersionSource) -> anyhow::Result<Docs> {
        Ok(Docs { commit: format!("commit-{}", source.version), pages: pages(&source.version) })
    }
}

/// Deterministic bag-of-words "embedding": texts sharing words are close, so the order of search
/// results is predictable.
fn fake_embedding(text: &str) -> Vec<f32> {
    let mut vector = vec![0f32; EMBEDDING_DIM];
    for word in text.to_lowercase().split(|c: char| !c.is_ascii_lowercase()).filter(|w| !w.is_empty()) {
        let hash = word.bytes().fold(0u32, |hash, byte| hash.wrapping_mul(31).wrapping_add(byte.into()));
        vector[hash as usize % EMBEDDING_DIM] += 1.;
    }
    let norm = vector.iter().map(|v| v * v).sum::<f32>().sqrt();
    vector.iter().map(|v| v / norm).collect()
}

/// Remembers every text sent for embedding.
#[derive(Default)]
struct FakeEmbedder(Mutex<Vec<String>>);

impl FakeEmbedder {
    fn embedded(&self) -> usize {
        self.0.lock().unwrap().len()
    }
}

impl DocumentEmbedder for FakeEmbedder {
    async fn embed_documents(&self, texts: Vec<String>) -> anyhow::Result<Vec<Vec<f32>>> {
        let vectors = texts.iter().map(|text| fake_embedding(text)).collect();
        self.0.lock().unwrap().extend(texts);
        Ok(vectors)
    }
}

impl QueryEmbedder for FakeEmbedder {
    fn embed_query<'a>(&'a self, text: &'a str) -> BoxFuture<'a, anyhow::Result<Vec<f32>>> {
        Box::pin(async move { Ok(fake_embedding(text)) })
    }
}

/// The tests share one database of their own, never the real index: one test at a time.
struct Db {
    pool: PgPool,
    embedder: FakeEmbedder,
    _turn: MutexGuard<'static, ()>,
}

static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static CREATED: OnceCell<()> = OnceCell::const_new();

impl Db {
    async fn new() -> Self {
        let turn = TURN.lock().await;
        let url = env_or("TEST_DATABASE_URL", "postgres://sage:sage@localhost:5432/semver_sage_test");
        CREATED
            .get_or_init(|| async {
                let (server, database) = url.rsplit_once('/').unwrap();
                let admin = create_pool(&format!("{server}/postgres")).unwrap();
                let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)")
                    .bind(database)
                    .fetch_one(&admin)
                    .await
                    .unwrap();
                if !exists {
                    let create = format!("CREATE DATABASE \"{database}\"");
                    sqlx::raw_sql(AssertSqlSafe(create)).execute(&admin).await.unwrap();
                }
            })
            .await;
        let pool = create_pool(&url).unwrap();
        run_migrations(&pool).await.unwrap();
        sqlx::raw_sql("TRUNCATE chunks, doc_versions, embedding_reuse").execute(&pool).await.unwrap();
        Self { pool, embedder: FakeEmbedder::default(), _turn: turn }
    }

    async fn with_versions(versions: &[&str]) -> Self {
        let db = Self::new().await;
        for version in versions {
            db.ingest(version).await.unwrap().unwrap();
        }
        db
    }

    async fn ingest(&self, version: &str) -> anyhow::Result<Option<IngestStats>> {
        let source = VersionSource {
            version: version.to_owned(),
            repo: "test/docs".to_owned(),
            reference: format!("v{version}"),
            paths: vec!["docs".to_owned()],
            docs_base_url: format!("https://docs.test/v{version}/"),
        };
        ingest_version(&self.pool, &self.embedder, &FakeDocs, &source).await
    }

    /// Stored rows as (url path, text, "first-last"), in a stable order.
    async fn rows(&self) -> Vec<(String, String, String)> {
        sqlx::query_as(
            "SELECT url_path, content, first_version_num / 1000000 || '-' || last_version_num / 1000000
               FROM chunks ORDER BY url_path, first_version_num",
        )
        .fetch_all(&self.pool)
        .await
        .unwrap()
    }

    async fn ranges(&self, text: &str) -> Vec<String> {
        self.rows().await.into_iter().filter(|(_, content, _)| content == text).map(|(.., range)| range).collect()
    }

    fn retriever(&self) -> Retriever {
        Retriever::new(self.pool.clone(), Arc::new(FakeEmbedder::default()))
    }
}

#[tokio::test]
async fn migrations_run_once() {
    let db = Db::new().await;
    assert!(run_migrations(&db.pool).await.unwrap().is_empty());
}

#[tokio::test]
async fn stores_the_first_version_as_new_rows() {
    let db = Db::new().await;
    let stats = db.ingest("1").await.unwrap().unwrap();
    assert_eq!(stats, IngestStats { pages: 2, chunks: 2, extended: 0, inserted: 2, embedded: 2 });
    let row = |path: &str, text: &str| (path.to_owned(), text.to_owned(), "1-1".to_owned());
    assert_eq!(db.rows().await, [row("guide/filters", FILTERS_V1), row("guide/install", INSTALL)]);
}

#[tokio::test]
async fn extends_unchanged_chunks_and_only_embeds_new_text() {
    let db = Db::with_versions(&["1"]).await;
    let stats = db.ingest("2").await.unwrap().unwrap();
    assert_eq!(stats, IngestStats { pages: 3, chunks: 3, extended: 1, inserted: 2, embedded: 2 });
    assert_eq!(db.ranges(INSTALL).await, ["1-2"]); // unchanged: one row spanning both versions
    assert_eq!(db.ranges(FILTERS_V1).await, ["1-1"]); // changed: the old text stops at v1
    assert_eq!(db.ranges(FILTERS_V2).await, ["2-2"]);
    assert_eq!(db.ranges(COMPOSABLES).await, ["2-2"]);
    assert_eq!(db.embedder.embedded(), 4);
}

#[tokio::test]
async fn text_that_comes_back_after_a_gap_gets_a_new_row_reusing_its_embedding() {
    let db = Db::with_versions(&["1", "2"]).await;
    let stats = db.ingest("3").await.unwrap().unwrap();
    assert_eq!((stats.extended, stats.inserted, stats.embedded), (1, 1, 0));
    assert_eq!(db.ranges(FILTERS_V1).await, ["1-1", "3-3"]); // not 1-3: it was absent from v2
    assert_eq!(db.ranges(INSTALL).await, ["1-2"]); // removed in v3
    assert_eq!(db.ranges(COMPOSABLES).await, ["2-3"]);
}

#[tokio::test]
async fn skips_a_version_that_is_already_ingested() {
    let db = Db::with_versions(&["1"]).await;
    assert_eq!(db.ingest("1").await.unwrap(), None);
    assert_eq!(db.rows().await.len(), 2);
}

#[tokio::test]
async fn refuses_an_older_version_than_the_newest_indexed_one_pointing_at_rebuild() {
    let db = Db::with_versions(&["2"]).await;
    let error = db.ingest("1").await.unwrap_err().to_string();
    assert!(error.contains("ascending order") && error.contains("rebuild vue"), "{error}");
}

#[tokio::test]
async fn records_each_version_with_its_docs_url_and_commit() {
    let db = Db::with_versions(&["1"]).await;
    let version: (String, String, String, i32) =
        sqlx::query_as("SELECT version, docs_base_url, source_commit, chunk_count FROM doc_versions")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(version, ("1".into(), "https://docs.test/v1/".into(), "commit-1".into(), 2));
}

#[tokio::test]
async fn rebuild_re_ingests_every_version_without_embedding_anything_again() {
    let mut db = Db::with_versions(&["1", "2", "3"]).await;
    let before = db.rows().await;
    assert_eq!(before.len(), 5);

    db.embedder = FakeEmbedder::default();
    // One per distinct text: FILTERS_V1 has two rows.
    assert_eq!(start_rebuild(&db.pool, Framework::Vue).await.unwrap(), 4);
    assert!(db.rows().await.is_empty());
    for version in ["1", "2", "3"] {
        db.ingest(version).await.unwrap();
    }
    finish_rebuild(&db.pool, Framework::Vue).await.unwrap();

    assert_eq!(db.rows().await, before);
    assert_eq!(db.embedder.embedded(), 0);
    let parked: i64 = sqlx::query_scalar("SELECT count(*) FROM embedding_reuse").fetch_one(&db.pool).await.unwrap();
    assert_eq!(parked, 0);
}

fn scope(version: Option<&str>) -> SearchScope {
    SearchScope {
        public: ResolvedScope {
            framework: Some(Framework::Vue),
            requested_version: version.map(str::to_owned),
            version: version.map(str::to_owned),
            source: ScopeSource::Question,
            note: None,
        },
        version_num: version.and_then(version_to_num),
    }
}

#[tokio::test]
async fn only_returns_text_that_exists_in_the_asked_version() {
    let db = Db::with_versions(&["1", "2", "3"]).await;
    let retriever = db.retriever();
    let mut found: HashMap<&str, Vec<String>> = HashMap::new();
    for version in ["1", "2", "3"] {
        let citations = retriever.search("filters", &scope(Some(version)), 10).await.unwrap();
        found.insert(version, citations.into_iter().map(|c| c.snippet).collect());
    }
    let has = |version: &str, text: &str| found[version].iter().any(|t| t == text);
    assert!(has("1", FILTERS_V1) && has("1", INSTALL) && found["1"].len() == 2);
    assert!(has("2", FILTERS_V2) && !has("2", FILTERS_V1));
    assert!(!has("3", INSTALL));
}

#[tokio::test]
async fn ranks_by_similarity_and_cites_the_asked_version_with_the_range_of_the_text() {
    let db = Db::with_versions(&["1", "2", "3"]).await;
    let retriever = db.retriever();
    let citations = retriever.search("reusable stateful logic composables", &scope(Some("3")), 6).await.unwrap();
    let best = &citations[0];
    assert_eq!((best.n, best.framework, best.page_title.as_str()), (1, Framework::Vue, "Composables"));
    assert_eq!((&*best.version, &*best.first_version, &*best.last_version), ("3", "2", "3"));
    assert_eq!(best.url, "https://docs.test/v3/guide/composables");

    // The asked version's URL, even for a row spanning versions.
    let citations = retriever.search("install the package with npm", &scope(Some("2")), 6).await.unwrap();
    let install = &citations[0];
    assert_eq!(install.url, "https://docs.test/v2/guide/install");
    assert_eq!((&*install.first_version, &*install.last_version), ("1", "2"));
}

#[tokio::test]
async fn returns_nothing_for_an_unindexed_version_of_a_known_framework() {
    let db = Db::with_versions(&["1"]).await;
    assert!(db.retriever().search("filters", &scope(None), 6).await.unwrap().is_empty());
}

/// Named ones end up with a generic plan, which parses the question's vector again for every row.
#[tokio::test]
async fn searches_leave_no_named_prepared_statement() {
    let db = Db::with_versions(&["1"]).await;
    let mut connection = db.pool.acquire().await.unwrap();
    for _ in 0..6 {
        sqlx::query("SELECT version FROM doc_versions WHERE version = $1")
            .bind("1")
            .fetch_all(&mut *connection)
            .await
            .unwrap();
    }
    let named: i64 =
        sqlx::query_scalar("SELECT count(*) FROM pg_prepared_statements").fetch_one(&mut *connection).await.unwrap();
    assert_eq!(named, 0);
}
