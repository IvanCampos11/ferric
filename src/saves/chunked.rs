//! Resumable uploads of save snapshots, sent in pieces.
//!
//! Some save folders zip to around 100 MB, more than a reverse proxy in
//! front of the server may accept in one request (or carry before its
//! timeout). A client declares the snapshot (size, SHA-256, platform,
//! parent), sends it in pieces of at most [`CHUNK_SIZE`] bytes, each at the
//! offset the server has reached, and finishes it. After a dropped
//! connection or a restart it asks where the upload stands and carries on
//! from there. See docs/client-api.md ("Cloud saves").
//!
//! Pieces are appended to `<data_dir>/tmp/save-uploads/<id>.part`.
//! Finishing runs exactly the checks of a single upload (zip, SHA-256,
//! conflict with the cloud version, quota, size limit) through
//! [`super::commit`]. A conflict or a full quota leaves the upload in place,
//! so the client can finish it with `force` once the player has chosen,
//! without sending it again.
//!
//! Each device has at most one upload per game; starting another replaces
//! it. Uploads idle for [`EXPIRE_AFTER`] are deleted with their data by the
//! hourly cleanup.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::Serialize;
use sqlx::{AssertSqlSafe, FromRow, SqlitePool};
use time::{Duration, OffsetDateTime};

use super::{NewSnapshot, Stored};
use crate::config::Config;
use crate::error::{Error, Result};
use crate::library::Platform;
use crate::state::AppState;
use crate::util::{new_id, now};

/// Largest piece accepted in one request. Small enough to pass proxies with
/// a 100 MB body limit, and to arrive within a ~100 s timeout on a slow
/// uplink; clients may send smaller pieces.
pub const CHUNK_SIZE: u64 = 16 * 1024 * 1024;
/// Uploads nothing arrived for in this long are deleted.
pub const EXPIRE_AFTER: Duration = Duration::days(2);
/// Part files without an upload are only removed once this old, so one
/// that is just being created is left alone.
const ORPHAN_GRACE: std::time::Duration = std::time::Duration::from_secs(3600);

/// Uploads being written to or finished right now. Pieces of one upload are
/// handled one at a time.
static BUSY: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[derive(Debug, Clone, FromRow)]
pub struct Session {
    pub id: String,
    pub user_id: String,
    pub client_id: String,
    pub game_id: String,
    pub platform: String,
    pub parent_id: Option<String>,
    pub forced: bool,
    pub size: i64,
    pub sha256: String,
    pub received: i64,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

const SESSION_COLUMNS: &str = "id, user_id, client_id, game_id, platform, parent_id, forced, \
     size, sha256, received, created_at, updated_at";

impl Session {
    pub fn expires_at(&self) -> OffsetDateTime {
        self.updated_at + EXPIRE_AFTER
    }

    pub fn size(&self) -> u64 {
        self.size.max(0) as u64
    }

    pub fn received(&self) -> u64 {
        self.received.max(0) as u64
    }
}

/// Where the upload stands, as clients see it.
#[derive(Debug, Serialize)]
pub struct SessionStatus {
    pub id: String,
    pub game_id: String,
    pub platform: String,
    pub parent_id: Option<String>,
    pub force: bool,
    pub size: u64,
    pub sha256: String,
    /// Bytes stored so far: the next piece starts here.
    pub received: u64,
    /// Largest piece the server accepts.
    pub chunk_size: u64,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    /// The upload is deleted if nothing arrives before this.
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
}

impl From<Session> for SessionStatus {
    fn from(session: Session) -> Self {
        SessionStatus {
            size: session.size(),
            received: session.received(),
            expires_at: session.expires_at(),
            chunk_size: CHUNK_SIZE,
            id: session.id,
            game_id: session.game_id,
            platform: session.platform,
            parent_id: session.parent_id,
            force: session.forced,
            sha256: session.sha256,
            created_at: session.created_at,
        }
    }
}

/// Folder holding the part files.
pub fn part_dir(config: &Config) -> PathBuf {
    config.temp_dir().join("save-uploads")
}

pub fn part_path(config: &Config, id: &str) -> PathBuf {
    part_dir(config).join(format!("{id}.part"))
}

pub fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Marks an upload as busy until dropped.
pub struct Busy(String);

impl Busy {
    pub fn claim(id: &str) -> Result<Busy> {
        let mut busy = BUSY.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if busy.iter().any(|other| other == id) {
            return Err(Error::Conflict(
                "another request for this upload is still in progress; try again shortly".into(),
            ));
        }
        busy.push(id.to_string());
        Ok(Busy(id.to_string()))
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        let mut busy = BUSY.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        busy.retain(|other| other != &self.0);
    }
}

pub struct NewSession<'a> {
    pub user_id: &'a str,
    pub client_id: &'a str,
    pub game_id: &'a str,
    pub platform: Platform,
    pub parent_id: Option<&'a str>,
    pub force: bool,
    pub size: u64,
    pub sha256: &'a str,
}

/// Start an upload. Refuses early what finishing would refuse anyway: too
/// large, over the quota, or based on saves the cloud has moved on from.
pub async fn create(state: &AppState, new: NewSession<'_>) -> Result<Session> {
    let (pool, config) = (&state.pool, &*state.config);
    let max = config.saves.max_snapshot_bytes();
    if new.size == 0 {
        return Err(Error::bad_request("a save snapshot can't be empty"));
    }
    if new.size > max {
        return Err(too_large(config));
    }
    if !is_sha256(new.sha256) {
        return Err(Error::bad_request("sha256 must be a hex SHA-256"));
    }
    let sha256 = new.sha256.to_ascii_lowercase();
    let head = super::head(pool, new.user_id, new.game_id).await?;
    if super::conflicts(head.as_ref(), new.parent_id, new.force, &sha256) {
        return Err(super::conflict());
    }
    super::check_quota(pool, config, new.user_id, new.game_id, new.size).await?;
    let dir = part_dir(config);
    tokio::fs::create_dir_all(&dir).await?;
    crate::util::ensure_free(&dir, new.size, config.server.min_free_mib)?;

    // One upload per device and game: a new one replaces the old.
    let replaced: Vec<String> = sqlx::query_scalar(
        "DELETE FROM save_uploads WHERE client_id = ? AND game_id = ? RETURNING id",
    )
    .bind(new.client_id)
    .bind(new.game_id)
    .fetch_all(pool)
    .await?;
    for id in replaced {
        remove_part(config, &id).await;
    }

    let timestamp = now();
    let session: Session = sqlx::query_as(AssertSqlSafe(format!(
        "INSERT INTO save_uploads (id, user_id, client_id, game_id, platform, parent_id, forced,
             size, sha256, received, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?)
         RETURNING {SESSION_COLUMNS}"
    )))
    .bind(new_id("saveupl"))
    .bind(new.user_id)
    .bind(new.client_id)
    .bind(new.game_id)
    .bind(new.platform.as_str())
    .bind(new.parent_id)
    .bind(new.force)
    .bind(new.size as i64)
    .bind(&sha256)
    .bind(timestamp)
    .bind(timestamp)
    .fetch_one(pool)
    .await
    .map_err(|error| match &error {
        sqlx::Error::Database(db) if db.is_foreign_key_violation() => Error::NotFound,
        _ => error.into(),
    })?;
    tokio::fs::File::create(part_path(config, &session.id)).await?;
    Ok(session)
}

/// An upload started by this device. Other devices' uploads don't exist as
/// far as the caller is concerned.
pub async fn get(pool: &SqlitePool, user_id: &str, client_id: &str, id: &str) -> Result<Session> {
    sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {SESSION_COLUMNS} FROM save_uploads WHERE id = ? AND user_id = ? AND client_id = ?"
    )))
    .bind(id)
    .bind(user_id)
    .bind(client_id)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::NotFound)
}

/// Record that the part file now holds `received` bytes (it held `before`).
pub async fn record_progress(
    pool: &SqlitePool,
    id: &str,
    before: u64,
    received: u64,
) -> Result<Session> {
    sqlx::query_as(AssertSqlSafe(format!(
        "UPDATE save_uploads SET received = ?, updated_at = ? WHERE id = ? AND received = ?
         RETURNING {SESSION_COLUMNS}"
    )))
    .bind(received as i64)
    .bind(now())
    .bind(id)
    .bind(before as i64)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| Error::Conflict("this upload changed while the piece arrived".into()))
}

/// Who finishes an upload: the device that started it.
pub struct Finisher<'a> {
    pub client_id: &'a str,
    pub device_name: &'a str,
}

/// Turn a complete upload into a snapshot, with the checks of a single
/// upload. `force` (the player chose this device's saves in a conflict)
/// overrides what the upload was started with.
///
/// A conflict, a full quota or a failing store leave the upload as it is,
/// to be finished again; data that turns out to be wrong (not a zip, a
/// different SHA-256) deletes it, and the client starts over.
pub async fn finish(
    state: &AppState,
    session: &Session,
    by: Finisher<'_>,
    force: bool,
) -> Result<Stored> {
    let (pool, config, stores) = (&state.pool, &*state.config, &state.stores);
    let _busy = Busy::claim(&session.id)?;
    // Fresh, now that no piece is being written.
    let session = get(pool, &session.user_id, by.client_id, &session.id).await?;
    let (size, received) = (session.size(), session.received());
    if received != size {
        return Err(Error::bad_request(format!(
            "{received} of {size} bytes have arrived; send the rest before finishing"
        )));
    }
    if size > config.saves.max_snapshot_bytes() {
        discard(pool, config, &session.id).await?;
        return Err(too_large(config));
    }
    let platform = Platform::parse(&session.platform)
        .ok_or_else(|| Error::Internal("invalid platform stored for save upload".into()))?;
    let part = part_path(config, &session.id);
    let checked = match super::check_received(&part, &session.sha256).await {
        Ok(checked) if checked.size == size => checked,
        Ok(_) => {
            discard(pool, config, &session.id).await?;
            return Err(Error::bad_request(
                "the upload doesn't have the declared size; upload it again",
            ));
        }
        Err(error @ Error::BadRequest(_)) => {
            discard(pool, config, &session.id).await?;
            return Err(error);
        }
        Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            discard(pool, config, &session.id).await?;
            return Err(Error::bad_request(
                "the server lost this upload's data; upload it again",
            ));
        }
        Err(error) => return Err(error),
    };

    let new = NewSnapshot {
        user_id: &session.user_id,
        client_id: Some(by.client_id),
        device_name: by.device_name,
        game_id: &session.game_id,
        platform,
        parent_id: session.parent_id.as_deref(),
        force: session.forced || force,
        sha256: &session.sha256,
    };
    let head = super::head(pool, new.user_id, new.game_id).await?;
    if let Some(head) = head.as_ref().filter(|head| head.sha256 == checked.sha256) {
        discard(pool, config, &session.id).await?;
        return Ok(Stored::Unchanged(head.clone()));
    }
    // Checked here too so the data stays for another try.
    if super::conflicts(head.as_ref(), new.parent_id, new.force, &checked.sha256) {
        return Err(super::conflict());
    }
    super::check_quota(pool, config, new.user_id, new.game_id, size).await?;
    state
        .stores
        .saves()
        .ensure_room(size, config.server.min_free_mib)?;

    // From here the part file is handed to the store: whatever happens, the
    // upload is used up.
    let result = super::commit(pool, config, stores, &part, &new, &checked).await;
    discard(pool, config, &session.id).await?;
    result
}

/// Delete an upload and its data.
pub async fn discard(pool: &SqlitePool, config: &Config, id: &str) -> Result<()> {
    sqlx::query("DELETE FROM save_uploads WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    remove_part(config, id).await;
    Ok(())
}

async fn remove_part(config: &Config, id: &str) {
    let _ = tokio::fs::remove_file(part_path(config, id)).await;
}

fn too_large(config: &Config) -> Error {
    Error::bad_request(format!(
        "save snapshots can be at most {} MiB on this server",
        config.saves.max_snapshot_mib
    ))
}

/// Delete uploads idle for longer than [`EXPIRE_AFTER`], and part files no
/// upload refers to (their game, player or device was deleted).
pub async fn expire(pool: &SqlitePool, config: &Config) -> Result<()> {
    let expired: Vec<String> =
        sqlx::query_scalar("DELETE FROM save_uploads WHERE updated_at < ? RETURNING id")
            .bind(now() - EXPIRE_AFTER)
            .fetch_all(pool)
            .await?;
    for id in &expired {
        tracing::info!(upload = %id, "expired idle save upload");
        remove_part(config, id).await;
    }

    let dir = part_dir(config);
    let Ok(mut entries) = tokio::fs::read_dir(&dir).await else {
        return Ok(());
    };
    let live: std::collections::HashSet<String> =
        sqlx::query_scalar::<_, String>("SELECT id FROM save_uploads")
            .fetch_all(pool)
            .await?
            .into_iter()
            .collect();
    let cutoff = std::time::SystemTime::now() - ORPHAN_GRACE;
    while let Some(entry) = entries.next_entry().await? {
        let path = entry.path();
        let orphan = part_id(&path).is_none_or(|id| !live.contains(id));
        let old = entry
            .metadata()
            .await
            .and_then(|meta| meta.modified())
            .is_ok_and(|modified| modified < cutoff);
        if orphan && old {
            tracing::info!(path = %path.display(), "removing leftover save upload data");
            let _ = tokio::fs::remove_file(&path).await;
        }
    }
    Ok(())
}

fn part_id(path: &Path) -> Option<&str> {
    path.file_name()?.to_str()?.strip_suffix(".part")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_hashes_and_part_files() {
        assert!(is_sha256(&"ab".repeat(32)));
        assert!(is_sha256(&"AB".repeat(32)));
        assert!(!is_sha256("abc"));
        assert!(!is_sha256(&"zz".repeat(32)));
        assert_eq!(
            part_id(Path::new("/tmp/save-uploads/saveupl_1.part")),
            Some("saveupl_1")
        );
        assert_eq!(part_id(Path::new("/tmp/save-uploads/other.tmp")), None);
    }

    #[test]
    fn one_request_per_upload_at_a_time() {
        let first = Busy::claim("saveupl_test").unwrap();
        assert!(matches!(
            Busy::claim("saveupl_test"),
            Err(Error::Conflict(_))
        ));
        let other = Busy::claim("saveupl_other").unwrap();
        drop(first);
        let again = Busy::claim("saveupl_test").unwrap();
        drop((other, again));
    }
}
