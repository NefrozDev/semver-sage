use std::{env, io::IsTerminal, net::Ipv4Addr, path::PathBuf, sync::Arc};

use anyhow::Context;
use semver_sage_api::{
    App, AppConfig,
    auth::{Auth, AuthConfig},
    router,
};
use semver_sage_core::{
    config::{ServerConfig, env_or},
    db::create_pool,
    embed::Embedder,
    llm::HttpLlm,
    migrate::run_migrations,
    retriever::Retriever,
};
use tokio::{net::TcpListener, signal};

/// `semver-sage-api` serves the API; `semver-sage-api migrate` applies the database migrations and
/// exits, so the app's image is all a deployment needs.
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_ansi(std::io::stdout().is_terminal())
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let config = ServerConfig::from_env();
    match env::args().nth(1).as_deref() {
        None => serve(config).await,
        Some("migrate") => {
            for name in run_migrations(&create_pool(&config.database_url)?).await? {
                tracing::info!("applied {name}");
            }
            tracing::info!("Database is up to date");
            Ok(())
        }
        Some(other) => anyhow::bail!("Unknown command {other}: expected `migrate`, or nothing to serve the API"),
    }
}

async fn serve(config: ServerConfig) -> anyhow::Result<()> {
    let pool = create_pool(&config.database_url)?;
    let embedder = Arc::new(Embedder::new(&config.embedding_model, &config.model_cache_dir));
    // In the background, so the first question isn't slow.
    tokio::spawn({
        let embedder = embedder.clone();
        async move {
            if let Err(err) = embedder.warm_up().await {
                tracing::error!("Embedder failed to load: {err:#}");
            }
        }
    });

    // Single-container deployments: also serve the built web app.
    let static_dir = env::var_os("STATIC_DIR").map(PathBuf::from).filter(|dir| dir.join("index.html").is_file());
    if let Some(dir) = &static_dir {
        tracing::info!("Serving web app from {}", dir.display());
    }
    let port: u16 = env_or("PORT", "3000").parse().context("PORT is not a port number")?;
    let app = router(
        App {
            retrieval: Arc::new(Retriever::new(pool.clone(), embedder)),
            llm: Arc::new(HttpLlm::new(config.llm)?),
            auth: Auth::new(AuthConfig::from_env()?, pool.clone())?,
            pool,
        },
        AppConfig {
            rate_limit: env_or("ASK_RATE_LIMIT", "").parse().ok().filter(|limit| *limit > 0).unwrap_or(20),
            trust_proxy: env_or("TRUST_PROXY", "") == "true",
            static_dir,
        },
    );
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).await?;
    // Nx waits for this line before it runs the end-to-end tests.
    tracing::info!("Application is running on: http://localhost:{port}/api");
    axum::serve(listener, app).with_graceful_shutdown(shutdown()).await?;
    Ok(())
}

/// Ctrl+C, or the SIGTERM of `docker stop`: as a container's first process, the API would otherwise
/// ignore it and be killed ten seconds later.
async fn shutdown() {
    #[cfg(unix)]
    let terminate = async {
        match signal::unix::signal(signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = signal::ctrl_c() => {}
        () = terminate => {}
    }
}
