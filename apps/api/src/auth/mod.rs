//! Signing in goes through the Synapse identity service (OpenID Connect): the account shared by
//! every Synapse Engineering app. Semver Sage then keeps its own session, only to show who is
//! signed in: asking questions never needs an account.

mod config;
mod cookies;
mod identity;
mod sessions;
pub mod tokens;

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    middleware,
    response::{AppendHeaders, IntoResponse, Response},
    routing::{get, post},
};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use time::{Duration, OffsetDateTime};

pub use self::{
    config::AuthConfig,
    sessions::{SessionUser, Sessions},
};
use self::{
    cookies::{Cookie, read_cookie},
    identity::{Callback, Identity, SignInChecks},
};
use crate::{
    App,
    http::{ApiError, Body, see_other},
    throttle::{Throttle, limit},
};

const SIGN_IN_TTL: Duration = Duration::minutes(10);
const CANCELLED: &str = "/?signIn=cancelled";
const FAILED: &str = "/?signIn=failed";

#[derive(Clone)]
pub struct Auth {
    config: Arc<AuthConfig>,
    identity: Identity,
    sessions: Sessions,
    session_cookie: Cookie,
    sign_in_cookie: Cookie,
}

impl Auth {
    pub fn new(config: AuthConfig, pool: PgPool) -> anyhow::Result<Self> {
        let (config, secure) = (Arc::new(config.clone()), config.secure_cookies);
        Ok(Self {
            identity: Identity::new(config.clone())?,
            sessions: Sessions::new(pool, config.session_days),
            session_cookie: Cookie { name: "semver_sage_session", path: "/api", secure },
            sign_in_cookie: Cookie { name: "semver_sage_sign_in", path: "/api/auth", secure },
            config,
        })
    }

    /// Cross-site request forgery: another site cannot sign people out.
    fn assert_from_this_site(&self, headers: &HeaderMap) -> Result<(), ApiError> {
        let source = headers.get(header::ORIGIN).or_else(|| headers.get(header::REFERER));
        let origin = source.and_then(|value| Url::parse(value.to_str().ok()?).ok()).map(|url| url.origin());
        if origin == Some(self.config.public_url.origin()) {
            Ok(())
        } else {
            Err(ApiError::new(StatusCode::FORBIDDEN, "Not from this site"))
        }
    }
}

/// `throttle` limits how often one client starts signing in.
pub fn routes(throttle: Throttle) -> Router<App> {
    Router::new()
        .route("/login", get(login).layer(middleware::from_fn_with_state(throttle, limit)))
        .route("/callback", get(callback))
        .route("/session", get(session))
        .route("/logout", post(logout))
        .route("/backchannel-logout", post(backchannel_logout))
        .route("/account-deleted", post(account_deleted))
}

/// A path of this site to come back to, never another site (open redirect).
fn safe_return_path(path: &str) -> &str {
    let elsewhere = ["//", "/\\", "/api/"].iter().any(|prefix| path.starts_with(prefix));
    if path.starts_with('/') && !elsewhere { path } else { "/" }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingSignIn {
    #[serde(flatten)]
    checks: SignInChecks,
    #[serde(default)]
    return_to: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoginQuery {
    #[serde(default)]
    return_to: String,
}

/// Sends the browser to the identity service, then back to `returnTo`.
async fn login(State(auth): State<Auth>, Query(query): Query<LoginQuery>) -> Result<Response, ApiError> {
    let (url, checks) = match auth.identity.start_sign_in().await {
        Ok(started) => started,
        Err(error) => {
            tracing::warn!("Sign-in unavailable: {error:#}");
            return see_other(FAILED);
        }
    };
    let pending = PendingSignIn { checks, return_to: safe_return_path(&query.return_to).to_owned() };
    let expires = OffsetDateTime::now_utc() + SIGN_IN_TTL;
    let cookie = auth.sign_in_cookie.set(&serde_json::to_string(&pending)?, expires)?;
    Ok(([(header::SET_COOKIE, cookie)], see_other(&url)?).into_response())
}

/// Back from the identity service. Without this browser's pending sign-in, or when the person went
/// back without signing in, the page says so; otherwise Semver Sage's session opens.
async fn callback(
    State(auth): State<Auth>,
    Query(callback): Query<Callback>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let pending = read_cookie(&headers, auth.sign_in_cookie.name)
        .and_then(|value| serde_json::from_str::<PendingSignIn>(&value).ok())
        .filter(|_| !callback.code.is_empty());
    let used = (header::SET_COOKIE, auth.sign_in_cookie.clear()?);
    let Some(PendingSignIn { checks, return_to }) = pending else {
        return Ok(([used], see_other(CANCELLED)?).into_response());
    };

    let opened = async {
        let (user, sid) = auth.identity.finish_sign_in(callback, checks).await?;
        auth.sessions.open(&user, sid.as_deref(), OffsetDateTime::now_utc()).await
    };
    match opened.await {
        Ok(session) => {
            let cookie = auth.session_cookie.set(&session.token, session.expires_at)?;
            let cookies = AppendHeaders([used, (header::SET_COOKIE, cookie)]);
            Ok((cookies, see_other(safe_return_path(&return_to))?).into_response())
        }
        Err(error) => {
            tracing::warn!("Sign-in failed: {error:#}");
            Ok(([used], see_other(FAILED)?).into_response())
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AuthSession {
    username: Option<String>,
    account_url: String,
}

/// Who is signed in, if anyone: always 200, so anonymous visitors see no error.
async fn session(State(auth): State<Auth>, headers: HeaderMap) -> Result<Json<AuthSession>, ApiError> {
    let user = match read_cookie(&headers, auth.session_cookie.name) {
        Some(token) => auth.sessions.find(&token, OffsetDateTime::now_utc()).await?,
        None => None,
    };
    Ok(Json(AuthSession { username: user.map(|user| user.username), account_url: auth.config.account_url.clone() }))
}

/// Ends Semver Sage's session and answers where to send the browser next: the identity service,
/// which signs out of every Synapse app.
async fn logout(State(auth): State<Auth>, headers: HeaderMap) -> Result<Response, ApiError> {
    auth.assert_from_this_site(&headers)?;
    if let Some(token) = read_cookie(&headers, auth.session_cookie.name) {
        auth.sessions.close(&token).await?;
    }
    let redirect_to = auth.identity.sign_out_url().await.unwrap_or_else(|error| {
        tracing::warn!("Signed out of Semver Sage only: {error:#}");
        "/".to_owned()
    });
    let cleared = [(header::SET_COOKIE, auth.session_cookie.clear()?)];
    Ok((cleared, Json(serde_json::json!({ "redirectTo": redirect_to }))).into_response())
}

/// Called by the identity service, not by browsers, when a session ends anywhere (Back-Channel
/// Logout).
async fn backchannel_logout(State(auth): State<Auth>, body: Body) -> Result<(), ApiError> {
    let token = body
        .field("logout_token")
        .as_str()
        .filter(|token| !token.is_empty())
        .ok_or_else(|| ApiError::bad_request("logout_token is required"))?;
    let ended = auth.identity.verify_logout_token(token).await.map_err(|error| {
        tracing::warn!("Logout token refused: {error:#}");
        ApiError::bad_request("Invalid logout token")
    })?;
    auth.sessions.end(&ended).await?;
    Ok(())
}

/// Called by the identity service when an account is deleted. The body is a signed notice.
async fn account_deleted(State(auth): State<Auth>, body: Body) -> Result<StatusCode, ApiError> {
    let Body::Notice(token) = body else {
        return Err(ApiError::bad_request("A signed notice is required"));
    };
    let sub = auth.identity.verify_account_deletion(&token).await.map_err(|error| {
        tracing::warn!("Deletion notice refused: {error:#}");
        ApiError::bad_request("Invalid deletion notice")
    })?;
    auth.sessions.forget(&sub).await?;
    tracing::info!("An account was deleted at the identity service: its sessions are gone");
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::safe_return_path;

    #[test]
    fn returns_to_a_path_of_this_site() {
        for path in ["/", "/?q=1", "/some/page"] {
            assert_eq!(safe_return_path(path), path);
        }
        for path in ["", "page", "https://evil.example", "//evil.example", "/\\evil.example", "/api/auth/logout"] {
            assert_eq!(safe_return_path(path), "/", "{path}");
        }
    }
}
