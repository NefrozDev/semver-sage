use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use time::{Duration, OffsetDateTime};

use super::tokens::EndedSession;

/// Who the header shows as signed in.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct SessionUser {
    pub sub: String,
    pub username: String,
}

pub struct OpenedSession {
    /// Goes into the cookie only: the database keeps its SHA-256.
    pub token: String,
    pub expires_at: OffsetDateTime,
}

fn hash(token: &str) -> String {
    Sha256::digest(token).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Semver Sage's own sessions, opened once the identity service vouched for the person.
#[derive(Clone)]
pub struct Sessions {
    pool: PgPool,
    ttl: Duration,
}

impl Sessions {
    pub fn new(pool: PgPool, days: i64) -> Self {
        Self { pool, ttl: Duration::days(days) }
    }

    pub async fn open(
        &self,
        user: &SessionUser,
        oidc_sid: Option<&str>,
        now: OffsetDateTime,
    ) -> anyhow::Result<OpenedSession> {
        let mut random = [0u8; 32];
        getrandom::fill(&mut random)?;
        let token = BASE64_URL_SAFE_NO_PAD.encode(random);
        let expires_at = now + self.ttl;
        // Expired sessions are swept here rather than by a scheduled job.
        sqlx::query("DELETE FROM sessions WHERE expires_at <= $1").bind(now).execute(&self.pool).await?;
        sqlx::query(
            "INSERT INTO sessions (token_hash, sub, username, oidc_sid, expires_at) VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(hash(&token))
        .bind(&user.sub)
        .bind(&user.username)
        .bind(oidc_sid)
        .bind(expires_at)
        .execute(&self.pool)
        .await?;
        Ok(OpenedSession { token, expires_at })
    }

    pub async fn find(&self, token: &str, now: OffsetDateTime) -> anyhow::Result<Option<SessionUser>> {
        Ok(sqlx::query_as("SELECT sub, username FROM sessions WHERE token_hash = $1 AND expires_at > $2")
            .bind(hash(token))
            .bind(now)
            .fetch_optional(&self.pool)
            .await?)
    }

    pub async fn close(&self, token: &str) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM sessions WHERE token_hash = $1").bind(hash(token)).execute(&self.pool).await?;
        Ok(())
    }

    /// A back-channel logout: the sessions of that identity session, or of the whole account.
    pub async fn end(&self, ended: &EndedSession) -> anyhow::Result<u64> {
        let query = match ended {
            EndedSession::Session(sid) => sqlx::query("DELETE FROM sessions WHERE oidc_sid = $1").bind(sid),
            EndedSession::Account(sub) => sqlx::query("DELETE FROM sessions WHERE sub = $1").bind(sub),
        };
        Ok(query.execute(&self.pool).await?.rows_affected())
    }

    /// The account was deleted: its sessions were all Semver Sage kept about it.
    pub async fn forget(&self, sub: &str) -> anyhow::Result<()> {
        self.end(&EndedSession::Account(sub.to_owned())).await?;
        Ok(())
    }
}
