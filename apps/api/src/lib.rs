//! The HTTP API: `POST /api/ask` (Server-Sent Events), versions, health, and the optional sign-in
//! with the Synapse account. Also serves the built web app when there is one.

pub mod answer;
pub mod ask;
pub mod auth;
pub mod http;
pub mod throttle;

#[cfg(test)]
mod fakes;

use std::{path::PathBuf, sync::Arc};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, FromRef, OriginalUri, State},
    http::{HeaderValue, Method, header::CACHE_CONTROL},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use semver_sage_core::{llm::LlmProvider, types::IndexedVersion};
use sqlx::PgPool;
use tower_http::{
    services::{ServeDir, ServeFile},
    set_header::SetResponseHeader,
};

use crate::{
    answer::Retrieval,
    auth::Auth,
    http::{ApiError, MAX_BODY_BYTES},
    throttle::{Throttle, limit},
};

#[derive(Clone)]
pub struct App {
    pub pool: PgPool,
    pub retrieval: Arc<dyn Retrieval>,
    pub llm: Arc<dyn LlmProvider>,
    pub auth: Auth,
}

impl FromRef<App> for Auth {
    fn from_ref(app: &App) -> Self {
        app.auth.clone()
    }
}

pub struct AppConfig {
    /// Requests per client address, route and minute, on the routes that cost something.
    pub rate_limit: usize,
    /// Behind a proxy, clients are told apart by the address it adds to X-Forwarded-For.
    pub trust_proxy: bool,
    /// The built web app, if it is served from here.
    pub static_dir: Option<PathBuf>,
}

pub fn router(app: App, config: AppConfig) -> Router {
    // One counter per route: signing in does not use up questions.
    let throttle = || Throttle::new(config.rate_limit, config.trust_proxy);
    let api = Router::new()
        .route("/ask", post(ask::ask).layer(middleware::from_fn_with_state(throttle(), limit)))
        .route("/versions", get(versions))
        .route("/health", get(health))
        .nest("/auth", auth::routes(throttle()))
        .fallback(unknown_route)
        .method_not_allowed_fallback(unknown_route)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(app);

    let router = Router::new().nest("/api", api);
    match config.static_dir {
        Some(dir) => {
            // Unknown paths get the page: its own router knows them.
            let files = ServeDir::new(&dir).fallback(ServeFile::new(dir.join("index.html")));
            let revalidate = HeaderValue::from_static("public, max-age=0");
            router.fallback_service(SetResponseHeader::if_not_present(files, CACHE_CONTROL, revalidate))
        }
        None => router.fallback(unknown_route),
    }
}

async fn unknown_route(method: Method, OriginalUri(uri): OriginalUri) -> ApiError {
    ApiError::not_found(format!("Cannot {method} {}", uri.path()))
}

async fn versions(State(app): State<App>) -> Result<Json<Vec<IndexedVersion>>, ApiError> {
    Ok(Json(app.retrieval.indexed_versions().await?))
}

async fn health(State(app): State<App>) -> Result<Response, ApiError> {
    sqlx::query("SELECT 1").execute(&app.pool).await?;
    Ok(Json(serde_json::json!({ "status": "ok", "llm": app.llm.name() })).into_response())
}
