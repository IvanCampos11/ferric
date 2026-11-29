//! Storage: every store, what it's used for, how much it holds, and
//! backups.

use std::collections::HashMap;
use std::time::Duration;

use rocket::request::FlashMessage;
use rocket::{get, post, State};
use rocket_dyn_templates::{context, Template};
use serde::Serialize;

use crate::auth::AdminUser;
use crate::error::Result;
use crate::state::AppState;
use crate::web::{flash_error, flash_success, flash_view, FormResult};

/// Checks that go over the network don't hold the page up for long.
const CHECK_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Serialize)]
struct StoreView {
    id: String,
    location: String,
    kind: &'static str,
    /// What it's used for ("cloud saves", "library main", …).
    roles: Vec<String>,
    /// `None` = reachable.
    problem: Option<String>,
    game_objects: i64,
    game_bytes: i64,
    snapshots: i64,
    snapshot_bytes: i64,
}

#[get("/admin/storage")]
pub async fn storage_page(
    state: &State<AppState>,
    admin: AdminUser,
    flash: Option<FlashMessage<'_>>,
) -> Result<Template> {
    let blobs: HashMap<String, (i64, i64)> = sqlx::query_as::<_, (String, i64, i64)>(
        "SELECT store, COUNT(*), COALESCE(SUM(size), 0) FROM blobs GROUP BY store",
    )
    .fetch_all(&state.pool)
    .await?
    .into_iter()
    .map(|(store, count, bytes)| (store, (count, bytes)))
    .collect();
    let snapshots: HashMap<String, (i64, i64)> = sqlx::query_as::<_, (String, i64, i64)>(
        "SELECT storage, COUNT(*), COALESCE(SUM(size), 0) FROM save_snapshots GROUP BY storage",
    )
    .fetch_all(&state.pool)
    .await?
    .into_iter()
    .map(|(store, count, bytes)| (store, (count, bytes)))
    .collect();

    let stores = &state.stores;
    let mut views = Vec::new();
    for store in stores.all() {
        let mut roles = Vec::new();
        if stores.saves().id() == store.id() {
            roles.push("cloud saves".to_string());
        }
        if stores.artwork().id() == store.id() {
            roles.push("artwork".to_string());
        }
        if stores.backups().id() == store.id() {
            roles.push("backups".to_string());
        }
        for library in &state.config.libraries {
            if stores
                .library(&library.id)
                .is_ok_and(|s| s.id() == store.id())
            {
                roles.push(format!("games in library {}", library.id));
            }
        }
        let problem = match tokio::time::timeout(CHECK_TIMEOUT, store.ping()).await {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(error.to_string()),
            Err(_) => Some("didn't answer within 5 seconds".into()),
        };
        let (game_objects, game_bytes) = blobs.get(store.id()).copied().unwrap_or_default();
        let (snapshot_count, snapshot_bytes) =
            snapshots.get(store.id()).copied().unwrap_or_default();
        views.push(StoreView {
            id: store.id().to_string(),
            location: store.describe(),
            kind: if store.is_local() {
                "Local folder"
            } else {
                "S3 bucket"
            },
            roles,
            problem,
            game_objects,
            game_bytes,
            snapshots: snapshot_count,
            snapshot_bytes,
        });
    }

    let latest_backup =
        match tokio::time::timeout(CHECK_TIMEOUT, crate::backup::latest(stores)).await {
            Ok(Ok(latest)) => latest,
            _ => None,
        };
    Ok(Template::render(
        "admin/storage",
        context! {
            title: "Storage",
            section: "storage",
            user: &admin.0,
            stores: views,
            backup_store: stores.backups().id(),
            backup_interval: state.config.backup.interval_hours,
            backup_keep: state.config.backup.keep,
            latest_backup: latest_backup.map(|at| {
                at.format(&time::format_description::well_known::Rfc3339).unwrap_or_default()
            }),
            flash: flash_view(flash),
        },
    ))
}

#[post("/admin/backup")]
pub async fn backup_now(state: &State<AppState>, _admin: AdminUser) -> FormResult {
    match crate::backup::run(&state.pool, &state.config, &state.stores).await {
        Ok(key) => flash_success(
            "/admin/storage",
            format!(
                "Database backed up to {key} in storage {}.",
                state.stores.backups().id()
            ),
        ),
        Err(error) => flash_error(
            "/admin/storage",
            crate::error::Error::Conflict(format!("Backup failed: {error}")),
        ),
    }
}
