use anyhow::Context;
use sqlx::{PgPool, postgres::PgPoolOptions};

/// Connects lazily, so a program starts while Postgres is still coming up.
pub fn create_pool(database_url: &str) -> anyhow::Result<PgPool> {
    PgPoolOptions::new().max_connections(10).connect_lazy(database_url).context("DATABASE_URL is not valid")
}

/// Formats an embedding as a pgvector literal, e.g. "[0.1,0.2]".
pub fn to_vector_literal(embedding: &[f32]) -> String {
    let values: Vec<String> = embedding.iter().map(f32::to_string).collect();
    format!("[{}]", values.join(","))
}
