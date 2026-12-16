//! Background manifest builder. Hashing a big game takes a while, so imports
//! return immediately and a single worker processes versions one at a time.

use std::sync::Arc;

use sqlx::SqlitePool;
use tokio::sync::mpsc;

use super::{content, manifest};
use crate::config::Config;
use crate::error::Result;
use crate::notify::Notifier;
use crate::storage::Stores;

enum Job {
    /// Hash a version's folder and store its manifest.
    Index(String),
    /// Copy a folder-served version into its library's store.
    Ingest(String),
}

#[derive(Clone)]
pub struct ManifestQueue {
    sender: mpsc::UnboundedSender<Job>,
}

impl ManifestQueue {
    pub fn enqueue(&self, version_id: impl Into<String>) {
        self.send(Job::Index(version_id.into()));
    }

    pub fn enqueue_ingest(&self, version_id: impl Into<String>) {
        self.send(Job::Ingest(version_id.into()));
    }

    fn send(&self, job: Job) {
        if self.sender.send(job).is_err() {
            tracing::error!("manifest worker has stopped; version will stay pending until restart");
        }
    }
}

/// Start the worker and queue every version left pending (e.g. by a
/// restart) or still waiting to be copied into its library's store.
pub async fn start(
    pool: SqlitePool,
    config: Arc<Config>,
    stores: Stores,
    notify: Notifier,
) -> Result<ManifestQueue> {
    let (sender, mut receiver) = mpsc::unbounded_channel::<Job>();
    let queue = ManifestQueue { sender };

    for id in super::pending_version_ids(&pool).await? {
        queue.enqueue(id);
    }
    for id in content::versions_to_ingest(&pool, &config, &stores).await? {
        queue.enqueue_ingest(id);
    }

    tokio::spawn(async move {
        while let Some(job) = receiver.recv().await {
            let (version_id, result) = match job {
                Job::Index(id) => {
                    let result = build(&pool, &config, &stores, &notify, &id).await;
                    (id, result)
                }
                Job::Ingest(id) => {
                    let result = content::ingest(&pool, &config, &stores, &id).await;
                    (id, result)
                }
            };
            if let Err(error) = result {
                tracing::error!(%version_id, %error, "manifest job failed");
            }
        }
    });

    Ok(queue)
}

async fn build(
    pool: &SqlitePool,
    config: &Config,
    stores: &Stores,
    notify: &Notifier,
    version_id: &str,
) -> Result<()> {
    let layout = config.manifest_layout;
    let version = match super::get_version(pool, version_id).await {
        Ok(version) => version,
        Err(crate::error::Error::NotFound) => return Ok(()), // deleted meanwhile
        Err(error) => return Err(error),
    };
    if version.manifest_status != "pending" && !version.reindexing {
        return Ok(());
    }
    let generation = version.index_generation;
    let game = super::get_game(pool, &version.game_id).await?;
    let dir = match super::version_root(config, &game, &version) {
        Ok(dir) => dir,
        Err(error) => {
            return super::store_manifest_failure(pool, version_id, &error.to_string(), generation)
                .await
        }
    };

    tracing::info!(game = %game.title, version = %version.name, "building manifest");
    let started = std::time::Instant::now();
    let files = super::loose::source_files(&version);
    let result = tokio::task::spawn_blocking(move || match files {
        Some(files) => manifest::generate_files(&dir, &files, layout),
        None => manifest::generate(&dir, layout),
    })
    .await;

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
            if !super::store_indexed_manifest(pool, version_id, &manifest, generation).await? {
                tracing::info!(game = %game.title, version = %version.name, "re-indexed again meanwhile; the newer build wins");
                return Ok(());
            }
            // New versions only, not re-indexed ones.
            if !version.reindexing {
                notify.version_ready(&game.title, &version.name);
            }
            // Libraries with storage keep their files there.
            if stores.library_storage(&game.library_id).is_some() {
                content::ingest(pool, config, stores, version_id).await?;
            }
            Ok(())
        }
        Ok(Err(error)) => {
            tracing::warn!(game = %game.title, version = %version.name, %error, "manifest failed");
            super::store_manifest_failure(pool, version_id, &error.to_string(), generation).await
        }
        Err(join_error) => {
            super::store_manifest_failure(pool, version_id, "manifest task crashed", generation)
                .await?;
            Err(crate::error::Error::Internal(join_error.to_string()))
        }
    }
}
