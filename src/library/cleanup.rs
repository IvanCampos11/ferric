//! Removing old versions: one at a time from a game's admin page, or
//! automatically beyond "keep the newest N" (per game, or a server-wide
//! default).
//!
//! Removing a version only forgets it; the blobs it alone used are deleted
//! by the regular garbage collection ([`super::content::collect_garbage`]),
//! which keeps anything another version or an unfinished upload still
//! needs. Version folders in a library stay on disk unless the admin asks
//! for them to be deleted.

use std::collections::HashMap;

use serde::Serialize;
use sqlx::SqlitePool;

use super::{Game, Version};
use crate::config::Config;
use crate::error::{Error, Result};

/// `settings` key of the server-wide default (absent or 0: keep all).
pub const KEEP_SETTING: &str = "versions.keep";
/// Upper bound for the setting, to catch typos.
pub const MAX_KEEP: u32 = 1000;

/// Bytes in stores that removing these versions would free: blobs they use
/// that no other version (in the same store) and no unfinished upload needs.
pub async fn freed_bytes(pool: &SqlitePool, version_ids: &[String]) -> Result<i64> {
    if version_ids.is_empty() {
        return Ok(0);
    }
    let ids = serde_json::to_string(version_ids).map_err(|e| Error::Internal(e.to_string()))?;
    Ok(sqlx::query_scalar(
        "SELECT COALESCE(SUM(b.size), 0) FROM blobs b
         JOIN (SELECT DISTINCT v.content_store AS store, vb.hash
               FROM version_blobs vb JOIN game_versions v ON v.id = vb.version_id
               WHERE v.id IN (SELECT value FROM json_each(?1))
                 AND v.content_store IS NOT NULL) gone
           ON gone.store = b.store AND gone.hash = b.hash
         WHERE NOT EXISTS (
               SELECT 1 FROM version_blobs vb JOIN game_versions v ON v.id = vb.version_id
               WHERE vb.hash = b.hash AND v.content_store = b.store
                 AND v.id NOT IN (SELECT value FROM json_each(?1)))
           AND NOT EXISTS (
               SELECT 1 FROM upload_blobs ub JOIN uploads u ON u.id = ub.upload_id
               WHERE ub.hash = b.hash AND u.store = b.store)",
    )
    .bind(ids)
    .fetch_one(pool)
    .await?)
}

/// The versions to remove so that each platform and channel keeps only its
/// newest `keep` (0: keep all). Current versions, and versions still being
/// indexed, are never removed, but count towards `keep`. `versions` must be
/// newest first (as [`super::list_versions`] returns them).
pub fn excess(versions: &[Version], keep: u32) -> Vec<&Version> {
    let slots: Vec<Slot> = versions
        .iter()
        .map(|version| Slot {
            platform: &version.platform,
            channel: &version.channel,
            removable: !version.is_current
                && version.manifest_status != "pending"
                && !version.reindexing,
        })
        .collect();
    excess_slots(&slots, keep)
        .into_iter()
        .map(|index| &versions[index])
        .collect()
}

struct Slot<'a> {
    platform: &'a str,
    channel: &'a str,
    removable: bool,
}

fn excess_slots(slots: &[Slot], keep: u32) -> Vec<usize> {
    if keep == 0 {
        return Vec::new();
    }
    let mut seen: HashMap<(&str, &str), u32> = HashMap::new();
    let mut excess = Vec::new();
    for (index, slot) in slots.iter().enumerate() {
        let count = seen.entry((slot.platform, slot.channel)).or_default();
        *count += 1;
        if *count > keep && slot.removable {
            excess.push(index);
        }
    }
    excess
}

/// The server-wide default (0: keep all).
pub async fn default_keep(pool: &SqlitePool) -> Result<u32> {
    let value: Option<String> = sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
        .bind(KEEP_SETTING)
        .fetch_optional(pool)
        .await?;
    Ok(value.and_then(|value| value.parse().ok()).unwrap_or(0))
}

/// Parse a "keep" form field: empty means `None`.
pub fn parse_keep(value: &str) -> Result<Option<u32>> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    match value.parse::<u32>() {
        Ok(keep) if keep <= MAX_KEEP => Ok(Some(keep)),
        _ => Err(Error::bad_request(format!(
            "enter a number of versions from 0 to {MAX_KEEP}, or leave it empty"
        ))),
    }
}

pub async fn set_default_keep(pool: &SqlitePool, keep: u32) -> Result<()> {
    crate::storage::settings::set(pool, KEEP_SETTING, &keep.to_string()).await
}

/// A game's own setting (`None`: use the server-wide default).
pub async fn set_game_keep(pool: &SqlitePool, game_id: &str, keep: Option<u32>) -> Result<()> {
    let done = sqlx::query("UPDATE games SET keep_versions = ? WHERE id = ?")
        .bind(keep.map(i64::from))
        .bind(game_id)
        .execute(pool)
        .await?;
    if done.rows_affected() == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// How many versions a game keeps: its own setting, else the default.
pub fn keep_for(game: &Game, default: u32) -> u32 {
    game.keep_versions
        .and_then(|keep| u32::try_from(keep).ok())
        .unwrap_or(default)
}

/// Old versions of one game that its setting would remove, and the space
/// in stores that would free.
#[derive(Debug, Serialize)]
pub struct Plan {
    pub keep: u32,
    pub versions: Vec<Version>,
    pub freed_bytes: i64,
}

pub async fn plan_for_game(pool: &SqlitePool, game: &Game, default: u32) -> Result<Plan> {
    let keep = keep_for(game, default);
    let versions = super::list_versions(pool, &game.id).await?;
    let versions: Vec<Version> = excess(&versions, keep).into_iter().cloned().collect();
    let ids: Vec<String> = versions.iter().map(|v| v.id.clone()).collect();
    Ok(Plan {
        keep,
        freed_bytes: freed_bytes(pool, &ids).await?,
        versions,
    })
}

/// Everything the settings would remove, across all games.
#[derive(Debug, Default, Serialize)]
pub struct Summary {
    pub games: usize,
    pub versions: usize,
    pub freed_bytes: i64,
}

pub async fn plan_all(pool: &SqlitePool) -> Result<(Summary, Vec<(Game, Plan)>)> {
    let default = default_keep(pool).await?;
    let mut plans = Vec::new();
    let mut ids = Vec::new();
    for item in super::list_games(pool, true).await? {
        let plan = plan_for_game(pool, &item.game, default).await?;
        if !plan.versions.is_empty() {
            ids.extend(plan.versions.iter().map(|v| v.id.clone()));
            plans.push((item.game, plan));
        }
    }
    let summary = Summary {
        games: plans.len(),
        versions: ids.len(),
        // Counted together: blobs shared only among removed versions count once.
        freed_bytes: freed_bytes(pool, &ids).await?,
    };
    Ok((summary, plans))
}

/// Remove a version from Ferric and, with `delete_folder`, its folder from
/// the library. Its blobs go at the next garbage collection.
pub async fn remove_version(
    pool: &SqlitePool,
    config: &Config,
    version: &Version,
    delete_folder: bool,
) -> Result<()> {
    let game = super::get_game(pool, &version.game_id).await?;
    super::delete_version(pool, &version.id).await?;
    if delete_folder {
        let dir = super::version_dir(config, &game, &version.name)?;
        if super::scan::is_real_dir(&dir).await {
            tokio::fs::remove_dir_all(&dir).await.map_err(|error| {
                Error::Conflict(format!(
                    "the version was removed from Ferric, but its folder could not be \
                     deleted ({error})"
                ))
            })?;
        }
    }
    Ok(())
}

/// Apply "keep the newest N" to one game (folders stay on disk). Returns
/// the names of the versions removed.
pub async fn prune_game(pool: &SqlitePool, config: &Config, game: &Game) -> Result<Vec<String>> {
    let plan = plan_for_game(pool, game, default_keep(pool).await?).await?;
    let mut removed = Vec::new();
    for version in plan.versions {
        remove_version(pool, config, &version, false).await?;
        removed.push(version.name);
    }
    Ok(removed)
}

/// Apply every game's setting. Returns how many versions were removed.
pub async fn prune_all(pool: &SqlitePool, config: &Config) -> Result<usize> {
    let (_, plans) = plan_all(pool).await?;
    let mut removed = 0;
    for (game, plan) in plans {
        for version in plan.versions {
            match remove_version(pool, config, &version, false).await {
                Ok(()) => removed += 1,
                Err(error) => tracing::warn!(
                    game = %game.title, version = %version.name, %error,
                    "removing an old version failed"
                ),
            }
        }
    }
    if removed > 0 {
        tracing::info!(removed, "removed old versions beyond the keep setting");
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_newest_per_platform_and_never_the_current_one() {
        // Newest first: (platform, name, removable).
        let list = [
            ("windows", "1.4", false), // still indexing
            ("windows", "1.3", true),
            ("windows", "1.2", false), // current
            ("windows", "1.1", true),
            ("windows", "1.0", true),
            ("linux", "1.0", false), // current
            ("linux", "0.9", true),
        ];
        let slots: Vec<Slot> = list
            .iter()
            .map(|(platform, _, removable)| Slot {
                platform,
                channel: "stable",
                removable: *removable,
            })
            .collect();
        let names = |keep| -> Vec<String> {
            excess_slots(&slots, keep)
                .into_iter()
                .map(|i| format!("{}/{}", list[i].0, list[i].1))
                .collect()
        };
        assert!(names(0).is_empty(), "0 keeps everything");
        assert_eq!(names(2), vec!["windows/1.1", "windows/1.0"]);
        assert_eq!(
            names(1),
            vec!["windows/1.3", "windows/1.1", "windows/1.0", "linux/0.9"]
        );
        assert!(names(5).is_empty());

        // Channels are counted separately.
        let beta = [
            Slot {
                platform: "linux",
                channel: "beta",
                removable: true,
            },
            Slot {
                platform: "linux",
                channel: "stable",
                removable: true,
            },
        ];
        assert!(excess_slots(&beta, 1).is_empty());
    }

    #[test]
    fn parses_the_setting() {
        assert_eq!(parse_keep("").unwrap(), None);
        assert_eq!(parse_keep(" 3 ").unwrap(), Some(3));
        assert_eq!(parse_keep("0").unwrap(), Some(0));
        assert!(parse_keep("-1").is_err());
        assert!(parse_keep("lots").is_err());
        assert!(parse_keep("100000").is_err());
    }
}
