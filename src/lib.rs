//! Ferric: a self-hosted game distribution server.

pub mod admin;
pub mod assets;
pub mod auth;
pub mod backup;
pub mod clients;
pub mod collections;
pub mod config;
pub mod db;
pub mod drill;
pub mod error;
pub mod integrity;
pub mod jobs;
pub mod library;
pub mod metadata;
pub mod notify;
pub mod rate_limit;
pub mod reports;
pub mod requests;
pub mod saves;
pub mod secrets;
pub mod state;
pub mod storage;
pub mod upgrade;
pub mod uploads;
pub mod util;
pub mod web;

use std::sync::{Arc, RwLock};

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
/// (manifest indexing, metadata lookups) and recurring jobs (see `jobs`).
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

    let stores = storage::Stores::load(&pool, &config).await?;
    tokio::fs::create_dir_all(config.temp_dir()).await?;
    let config = Arc::new(config);
    let notify = notify::Notifier::start(config.notifications.webhook_url.as_deref());
    let manifests = library::worker::start(
        pool.clone(),
        Arc::clone(&config),
        stores.clone(),
        notify.clone(),
    )
    .await?;
    let steamgriddb_key = metadata::artwork_key::SteamGridDbKey::load(&pool, &config).await?;
    let metadata = metadata::start(
        pool.clone(),
        Arc::clone(&config),
        stores.clone(),
        steamgriddb_key.clone(),
    )
    .await?;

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
        stores,
        limits: Arc::new(RateLimits::default()),
        manifests,
        manifest_cache: Default::default(),
        metadata,
        steamgriddb_key,
        last_scan: Arc::new(RwLock::new(None)),
        scan_lock: Arc::new(tokio::sync::Mutex::new(())),
        integrity_lock: Arc::new(tokio::sync::Mutex::new(())),
        notify,
    };

    jobs::start(&state);

    Ok(rocket::custom(figment)
        .manage(state)
        .attach(Template::custom(web::customize_templates))
        .attach(web::SecurityHeaders)
        .attach(web::CrossSiteGuard::new(&config))
        .mount("/", web::routes())
        .mount("/", auth::routes::routes())
        .mount("/", library::routes::routes())
        .mount("/", clients::routes::routes())
        .mount("/", admin::routes())
        .mount("/", requests::routes::routes())
        .mount("/", assets::routes())
        .mount("/api/v1/client", clients::api::routes())
        .mount("/api/v1/client", uploads::api::routes())
        .mount("/api/v1/client", saves::api::routes())
        .mount("/api/v1/client", reports::api::routes())
        .mount("/api/v1/client", collections::api::routes())
        .mount("/", saves::routes::routes())
        .mount("/static", FileServer::from(&config.server.static_dir))
        .register("/", web::catchers()))
}

/// Run the server until shutdown.
pub async fn serve(config: Config) -> Result<()> {
    let pool = upgrade::open(&config).await?;
    bootstrap(&pool, &config).await?;

    if config.libraries.is_empty() {
        tracing::warn!("no [[library]] folders configured; nothing can be imported yet");
    }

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
