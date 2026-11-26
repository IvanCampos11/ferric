//! Ferric: a self-hosted game distribution server.

pub mod admin;
pub mod assets;
pub mod auth;
pub mod clients;
pub mod config;
pub mod db;
pub mod error;
pub mod library;
pub mod metadata;
pub mod rate_limit;
pub mod saves;
pub mod state;
pub mod uploads;
pub mod util;
pub mod web;

use std::sync::{Arc, RwLock};
use std::time::Duration;

use rocket::data::{Limits, ToByteUnit};
use rocket::figment::Figment;
use rocket::fs::FileServer;
use rocket::{Build, Rocket};
use rocket_dyn_templates::Template;
use sqlx::SqlitePool;

use crate::config::Config;
use crate::error::{Error, Result};
use crate::rate_limit::RateLimits;
use crate::state::AppState;

/// Assemble the Rocket application. Also starts the background workers
/// (manifest indexing, metadata lookups, scheduled library scans).
pub async fn build_rocket(config: Config, pool: SqlitePool) -> Result<Rocket<Build>> {
    for (what, dir) in [
        ("server.templates_dir", &config.server.templates_dir),
        ("server.static_dir", &config.server.static_dir),
    ] {
        if !dir.is_dir() {
            return Err(Error::Internal(format!(
                "{what} {:?} does not exist (run from the repository root or set it in ferric.toml)",
                dir
            )));
        }
    }

    let config = Arc::new(config);
    let manifests = library::worker::start(pool.clone(), Arc::clone(&config)).await?;
    let metadata = metadata::start(pool.clone(), Arc::clone(&config)).await?;

    // Rocket is configured from ferric.toml only (no Rocket.toml / ROCKET_* env).
    let mut figment = Figment::from(rocket::Config::default())
        .merge(("address", config.server.host.clone()))
        .merge(("port", config.server.port))
        .merge(("template_dir", config.server.templates_dir.clone()))
        .merge(("ident", "Ferric"))
        .merge(("cli_colors", false))
        // Image uploads go through multipart forms.
        .merge((
            "limits",
            Limits::default()
                .limit("file", 11.mebibytes())
                .limit("data-form", 23.mebibytes()),
        ));
    figment = match &config.server.ip_header {
        Some(header) => figment.merge(("ip_header", header.clone())),
        None => figment.merge(("ip_header", false)),
    };

    let state = AppState {
        pool,
        config: Arc::clone(&config),
        limits: Arc::new(RateLimits::default()),
        manifests,
        manifest_cache: Default::default(),
        metadata,
        last_scan: Arc::new(RwLock::new(None)),
        scan_lock: Arc::new(tokio::sync::Mutex::new(())),
    };

    if config.scan.auto_import && config.scan.interval_minutes > 0 {
        let scan_state = state.clone();
        let interval = Duration::from_secs(config.scan.interval_minutes * 60);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(5)).await;
            loop {
                if let Err(error) = library::scan::run(&scan_state).await {
                    tracing::warn!(%error, "scheduled library scan failed");
                }
                tokio::time::sleep(interval).await;
            }
        });
    }

    Ok(rocket::custom(figment)
        .manage(state)
        .attach(Template::custom(web::customize_templates))
        .attach(web::SecurityHeaders)
        .mount("/", web::routes())
        .mount("/", auth::routes::routes())
        .mount("/", library::routes::routes())
        .mount("/", clients::routes::routes())
        .mount("/", admin::routes())
        .mount("/", assets::routes())
        .mount("/api/v1/client", clients::api::routes())
        .mount("/api/v1/client", uploads::api::routes())
        .mount("/api/v1/client", saves::api::routes())
        .mount("/", saves::routes::routes())
        .mount("/static", FileServer::from(&config.server.static_dir))
        .register("/", web::catchers()))
}

/// Run the server until shutdown.
pub async fn serve(config: Config) -> Result<()> {
    let pool = db::connect(&config.database_path()).await?;
    bootstrap(&pool, &config).await?;

    if config.libraries.is_empty() {
        tracing::warn!("no [[library]] folders configured; nothing can be imported yet");
    }

    let prune_pool = pool.clone();
    let prune_config = config.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(3600));
        loop {
            interval.tick().await;
            if let Err(error) = auth::prune_expired(&prune_pool).await {
                tracing::warn!(%error, "pruning expired sessions failed");
            }
            if let Err(error) = uploads::expire(&prune_pool, &prune_config).await {
                tracing::warn!(%error, "cleaning up stale uploads failed");
            }
            if let Err(error) = saves::sweep(&prune_pool, &prune_config).await {
                tracing::warn!(%error, "cleaning up save files failed");
            }
        }
    });

    let rocket = build_rocket(config, pool).await?;
    rocket
        .launch()
        .await
        .map_err(|error| Error::Internal(format!("server failed: {error}")))?;
    Ok(())
}

/// On a fresh install, print a one-time admin invite so the first account
/// can be created from the browser.
async fn bootstrap(pool: &SqlitePool, config: &Config) -> Result<()> {
    if auth::user_count(pool).await? > 0 {
        return Ok(());
    }
    let token = auth::create_invite(pool, None, true, 1).await?;
    tracing::warn!(
        "no users exist yet. Create the admin account here (valid 24h): {}",
        auth::invite_url(&config.server.public_url, &token)
    );
    Ok(())
}
