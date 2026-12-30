use anyhow::Context;
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};

/// Connects lazily, so a program starts while Postgres is still coming up.
pub fn create_pool(database_url: &str) -> anyhow::Result<PgPool> {
    let options: PgConnectOptions = database_url.parse().context("DATABASE_URL is not valid")?;
    // No named prepared statements: after five runs Postgres gives them a generic plan, which parses
    // the question's vector again for every row (145 ms per search instead of 20).
    Ok(PgPoolOptions::new().max_connections(10).connect_lazy_with(options.statement_cache_capacity(0)))
}

/// Formats an embedding as a pgvector literal, e.g. "[0.1,0.2]".
pub fn to_vector_literal(embedding: &[f32]) -> String {
    let values: Vec<String> = embedding.iter().map(f32::to_string).collect();
    format!("[{}]", values.join(","))
}
