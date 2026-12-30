use anyhow::Context;
use sqlx::{AssertSqlSafe, PgPool};

/// `db/migrations`, compiled in: a program can migrate its database without shipping the files.
const MIGRATIONS: &[(&str, &str)] = &[
    ("001_chunks.sql", include_str!("../../../../db/migrations/001_chunks.sql")),
    ("002_embedding_reuse.sql", include_str!("../../../../db/migrations/002_embedding_reuse.sql")),
    ("003_drop_full_text.sql", include_str!("../../../../db/migrations/003_drop_full_text.sql")),
    ("004_exact_vector_search.sql", include_str!("../../../../db/migrations/004_exact_vector_search.sql")),
    ("005_sessions.sql", include_str!("../../../../db/migrations/005_sessions.sql")),
];

/// Applies the migrations a database is missing, in name order, each in its own transaction.
/// `schema_migrations` is the table the TypeScript CLI used, so existing databases carry on.
pub async fn run_migrations(pool: &PgPool) -> anyhow::Result<Vec<&'static str>> {
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
           name       text PRIMARY KEY,
           applied_at timestamptz NOT NULL DEFAULT now()
         )",
    )
    .execute(pool)
    .await?;
    let applied: Vec<String> = sqlx::query_scalar("SELECT name FROM schema_migrations").fetch_all(pool).await?;

    let mut ran = Vec::new();
    for (name, sql) in MIGRATIONS.iter().filter(|(name, _)| !applied.iter().any(|a| a == name)) {
        let mut tx = pool.begin().await?;
        sqlx::raw_sql(AssertSqlSafe(*sql))
            .execute(&mut *tx)
            .await
            .with_context(|| format!("Migration {name} failed"))?;
        sqlx::query("INSERT INTO schema_migrations (name) VALUES ($1)").bind(name).execute(&mut *tx).await?;
        tx.commit().await?;
        tracing::info!("applied {name}");
        ran.push(*name);
    }
    Ok(ran)
}

#[cfg(test)]
mod tests {
    use super::MIGRATIONS;

    #[test]
    fn every_migration_file_is_compiled_in_name_order() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../db/migrations");
        let mut files: Vec<String> =
            std::fs::read_dir(dir).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).collect();
        files.sort();
        assert_eq!(files, MIGRATIONS.iter().map(|(name, _)| *name).collect::<Vec<_>>());
    }
}
