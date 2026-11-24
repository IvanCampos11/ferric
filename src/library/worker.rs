//! Background manifest builder. Hashing a big game takes a while, so imports
//! return immediately and a single worker processes versions one at a time.

use std::sync::Arc;

use sqlx::SqlitePool;
use tokio::sync::mpsc;

use super::manifest;
use crate::config::Config;
use crate::error::Result;

#[derive(Clone)]
pub struct ManifestQueue {
    sender: mpsc::UnboundedSender<String>,
}

impl ManifestQueue {
    pub fn enqueue(&self, version_id: impl Into<String>) {
        if self.sender.send(version_id.into()).is_err() {
            tracing::error!("manifest worker has stopped; version will stay pending until restart");
        }
    }
}

/// Start the worker and queue every version left pending (e.g. by a restart).
pub async fn start(pool: SqlitePool, config: Arc<Config>) -> Result<ManifestQueue> {
    let (sender, mut receiver) = mpsc::unbounded_channel::<String>();
    let queue = ManifestQueue { sender };

    for id in super::pending_version_ids(&pool).await? {
        queue.enqueue(id);
    }

    tokio::spawn(async move {
        while let Some(version_id) = receiver.recv().await {
            if let Err(error) = build(&pool, &config, &version_id).await {
                tracing::error!(%version_id, %error, "manifest job failed");
            }
        }
    });

    Ok(queue)
}

async fn build(pool: &SqlitePool, config: &Config, version_id: &str) -> Result<()> {
    let layout = config.manifest_layout;
    let version = match super::get_version(pool, version_id).await {
        Ok(version) => version,
        Err(crate::error::Error::NotFound) => return Ok(()), // deleted meanwhile
        Err(error) => return Err(error),
    };
    if version.manifest_status != "pending" {
        return Ok(());
    }
    let game = super::get_game(pool, &version.game_id).await?;
    let dir = match super::version_dir(config, &game, &version.name) {
        Ok(dir) => dir,
        Err(error) => {
            return super::store_manifest_failure(pool, version_id, &error.to_string()).await
        }
    };

    tracing::info!(game = %game.title, version = %version.name, "building manifest");
    let started = std::time::Instant::now();
    let result = tokio::task::spawn_blocking(move || manifest::generate(&dir, layout)).await;

    match result {
        Ok(Ok(manifest)) => {
            tracing::info!(
                game = %game.title,
                version = %version.name,
                files = manifest.files.len(),
                packs = manifest.packs.len(),
                bytes = manifest.total_size,
                elapsed = ?started.elapsed(),
                "manifest ready"
            );
            super::store_manifest(pool, version_id, &manifest).await
        }
        Ok(Err(error)) => {
            tracing::warn!(game = %game.title, version = %version.name, %error, "manifest failed");
            super::store_manifest_failure(pool, version_id, &error.to_string()).await
        }
        Err(join_error) => {
            super::store_manifest_failure(pool, version_id, "manifest task crashed").await?;
            Err(crate::error::Error::Internal(join_error.to_string()))
        }
    }
}
