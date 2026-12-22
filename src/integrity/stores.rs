//! Game chunks, packs and cloud saves in each store.

use std::collections::HashSet;

use super::sample::DAMAGED_IN_BUCKET;
use super::throttle::hash_reader;
use super::Run;
use crate::error::{Error, Result};
use crate::library::content::blob_key;
use crate::storage::Store;

/// Objects missing from a store before it counts as misconfigured rather
/// than emptied (when they're also more than half of what was checked).
const SUSPICIOUS_MISSING: usize = 2;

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

    // Look at everything first, act afterwards.
    let blobs: Vec<String> = sqlx::query_scalar("SELECT hash FROM blobs WHERE store = ?")
        .bind(store.id())
        .fetch_all(&pool)
        .await?;
    let mut checked = 0;
    let mut blob_problems = Vec::new();
    for hash in blobs {
        let key = blob_key(&hash);
        let problem = object_problem(run, store, listed.as_ref(), &key, &hash).await?;
        run.report.blobs += 1;
        checked += 1;
        if let Some(problem) = problem {
            blob_problems.push((hash, problem));
        }
    }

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
    let mut snapshots_checked = Vec::new();
    let mut snapshot_problems = Vec::new();
    for (id, sha256, username, title) in snapshots {
        let key = crate::saves::snapshot_key(&id);
        let problem = object_problem(run, store, listed.as_ref(), &key, &sha256).await?;
        run.report.snapshots += 1;
        checked += 1;
        if let Some(problem) = problem {
            snapshot_problems.push((id.clone(), username, title, problem));
        }
        snapshots_checked.push(id);
    }

    // Most of a store missing means the wrong bucket, prefix or folder (or a
    // disk that isn't mounted) far more often than lost data. Hiding and
    // forgetting everything would turn a config mistake into real damage:
    // report the store instead and leave every record as it is.
    let missing = blob_problems
        .iter()
        .map(|(_, problem)| problem)
        .chain(snapshot_problems.iter().map(|(.., problem)| problem))
        .filter(|problem| problem.starts_with(MISSING))
        .count();
    if missing >= SUSPICIOUS_MISSING && missing * 2 > checked {
        return Err(Error::Storage(format!(
            "{missing} of the {checked} objects Ferric keeps there are missing. Is it the \
             right bucket, prefix or folder, and is the disk mounted? Nothing was hidden or \
             forgotten; fix the storage settings and check again"
        )));
    }

    for (hash, problem) in blob_problems {
        blob_damaged(run, store, &hash, &problem).await?;
    }
    for id in snapshots_checked {
        run.checked_snapshots.insert(id);
    }
    for (id, username, title, problem) in snapshot_problems {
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
    Ok(())
}

/// How every "missing" problem starts.
const MISSING: &str = "missing";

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
/// and forget it so re-indexing or a new upload stores it again (over the
/// bad copy, which is left in place until then).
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
