//! Game chunks, packs and cloud saves in each store.

use std::collections::HashSet;

use super::sample::DAMAGED_IN_BUCKET;
use super::throttle::hash_reader;
use super::Run;
use crate::error::Result;
use crate::library::content::blob_key;
use crate::storage::Store;

pub(super) async fn check_store(run: &mut Run<'_>, store: &Store) -> Result<()> {
    let pool = run.state.pool.clone();
    // On buckets, only what's missing (from a listing).
    let listed: Option<HashSet<String>> = if store.is_local() {
        None
    } else {
        let mut keys: HashSet<String> = store
            .list("blobs/")
            .await?
            .into_iter()
            .map(|object| object.key)
            .collect();
        keys.extend(
            store
                .list("saves/")
                .await?
                .into_iter()
                .map(|object| object.key),
        );
        Some(keys)
    };

    // Game chunks and packs.
    let blobs: Vec<String> = sqlx::query_scalar("SELECT hash FROM blobs WHERE store = ?")
        .bind(store.id())
        .fetch_all(&pool)
        .await?;
    for hash in blobs {
        let key = blob_key(&hash);
        let problem = object_problem(run, store, listed.as_ref(), &key, &hash).await?;
        run.report.blobs += 1;
        if let Some(problem) = problem {
            blob_damaged(run, store, &hash, &problem).await?;
        }
    }

    // Cloud saves.
    let snapshots: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT s.id, s.sha256, COALESCE(u.username, 'a deleted user'), COALESCE(g.title, '?')
         FROM save_snapshots s
         LEFT JOIN users u ON u.id = s.user_id
         LEFT JOIN games g ON g.id = s.game_id
         WHERE s.storage = ?",
    )
    .bind(store.id())
    .fetch_all(&pool)
    .await?;
    for (id, sha256, username, title) in snapshots {
        let key = crate::saves::snapshot_key(&id);
        let problem = object_problem(run, store, listed.as_ref(), &key, &sha256).await?;
        run.report.snapshots += 1;
        run.checked_snapshots.insert(id.clone());
        if let Some(problem) = problem {
            run.damaged_snapshots.insert(id.clone());
            run.issue(
                "snapshot",
                &id,
                format!("{username}'s cloud save for {title}"),
                format!(
                    "{problem} in storage {}. Skipped: the cloud version falls back to the \
                     newest good snapshot.",
                    store.id()
                ),
            );
        }
    }
    Ok(())
}

/// What's wrong with one stored object, if anything. Local stores are
/// re-hashed; on buckets (`listed`) the object must be listed, and a random
/// sample is downloaded and re-hashed too.
async fn object_problem(
    run: &mut Run<'_>,
    store: &Store,
    listed: Option<&HashSet<String>>,
    key: &str,
    expected: &str,
) -> Result<Option<String>> {
    let Some(keys) = listed else {
        return Ok(match store.get(key).await? {
            None => Some("missing".into()),
            Some(mut reader) => {
                let actual = hash_reader(&mut reader, &mut run.throttle).await?;
                (actual != expected).then(|| "damaged (doesn't match its SHA-256)".into())
            }
        });
    };
    if !keys.contains(key) {
        return Ok(Some("missing from the bucket".into()));
    }
    if !run.sampler.pick() {
        return Ok(None);
    }
    Ok(match store.get(key).await? {
        None => Some("missing from the bucket".into()),
        Some(mut reader) => {
            let actual = run.sample_hash(&mut reader).await?;
            (actual != expected).then(|| DAMAGED_IN_BUCKET.into())
        }
    })
}

/// A game chunk or pack is gone or wrong: hide the versions that need it,
/// and forget it so re-indexing or a new upload stores it again.
async fn blob_damaged(run: &mut Run<'_>, store: &Store, hash: &str, problem: &str) -> Result<()> {
    let pool = run.state.pool.clone();
    let versions: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT v.id, g.title, v.name FROM version_blobs vb
         JOIN game_versions v ON v.id = vb.version_id
         JOIN games g ON g.id = v.game_id
         WHERE vb.hash = ? AND v.content_store = ?",
    )
    .bind(hash)
    .bind(store.id())
    .fetch_all(&pool)
    .await?;
    sqlx::query("DELETE FROM blobs WHERE store = ? AND hash = ?")
        .bind(store.id())
        .bind(hash)
        .execute(&pool)
        .await?;
    if store.is_local() {
        store.delete(&blob_key(hash)).await?;
    }
    run.issue(
        "blob",
        &format!("{}/{hash}", store.id()),
        format!("Game data in storage {}", store.id()),
        format!("{} is {problem}", &hash[..12.min(hash.len())]),
    );
    for (id, title, name) in versions {
        run.checked_versions.insert(id.clone());
        run.damaged_versions.insert(id.clone());
        run.issue(
            "version",
            &id,
            format!("{title} {name}"),
            format!(
                "part of its files is {problem} in storage {}. Hidden from players until it's \
                 re-indexed from its folder or the game is uploaded again.",
                store.id()
            ),
        );
    }
    Ok(())
}

/// Versions flagged by an earlier run whose missing game data was forgotten
/// then: still hidden until they're re-indexed or uploaded again.
pub(super) async fn still_damaged(run: &mut Run<'_>) -> Result<()> {
    let versions: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT v.id, g.title, v.name FROM game_versions v JOIN games g ON g.id = v.game_id
         WHERE v.damaged = 1",
    )
    .fetch_all(&run.state.pool)
    .await?;
    for (id, title, name) in versions {
        if run.checked_versions.contains(&id) {
            continue;
        }
        run.issue(
            "version",
            &id,
            format!("{title} {name}"),
            "part of its files was found damaged or missing by an earlier check. Hidden from \
             players until it's re-indexed from its folder or the game is uploaded again."
                .into(),
        );
    }
    Ok(())
}
