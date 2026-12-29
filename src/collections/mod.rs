//! Favourites and custom collections, private to each player.
//!
//! Every write is safe to repeat: clients choose collection ids, and adding
//! or removing a game twice changes nothing. Deleted collections leave a
//! marker so a device that was offline can't recreate them. Games that are
//! archived or in the trash keep their place but aren't listed.

pub mod api;

use serde::Serialize;
use sqlx::SqlitePool;

use crate::error::{Error, Result};
use crate::util::now;

/// Id of the built-in favourites collection.
pub const FAVOURITES: &str = "favourites";
const FAVOURITES_NAME: &str = "Favourites";

/// Custom collections per player; favourites doesn't count.
pub const MAX_COLLECTIONS: i64 = 100;
/// Games per collection, hidden ones included.
pub const MAX_GAMES: i64 = 1000;
pub const MAX_NAME_CHARS: usize = 64;
/// Deletion markers kept per player.
const KEEP_DELETED: i64 = 500;

#[derive(Debug, Clone, Serialize)]
pub struct Collection {
    pub id: String,
    pub name: String,
    /// Games the player can see, in the order they were added.
    pub game_ids: Vec<String>,
}

fn check_id(id: &str) -> Result<()> {
    let valid = (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if valid {
        Ok(())
    } else {
        Err(Error::bad_request(
            "a collection id must be 1-64 letters, digits, '-' or '_'",
        ))
    }
}

fn check_custom_id(id: &str) -> Result<()> {
    check_id(id)?;
    if id.eq_ignore_ascii_case(FAVOURITES) {
        return Err(Error::bad_request("favourites can't be renamed or deleted"));
    }
    Ok(())
}

fn clean_name(name: &str) -> Result<&str> {
    let name = name.trim();
    if name.is_empty()
        || name.chars().count() > MAX_NAME_CHARS
        || name.chars().any(char::is_control)
    {
        return Err(Error::bad_request(format!(
            "a collection name must be 1-{MAX_NAME_CHARS} printable characters"
        )));
    }
    Ok(name)
}

/// The player's collections: favourites first (even when empty), then the
/// others by name.
pub async fn list(pool: &SqlitePool, user_id: &str) -> Result<Vec<Collection>> {
    // One statement, so the answer is a consistent snapshot.
    let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT c.id, c.name, g.id
         FROM collections c
         LEFT JOIN collection_games m ON m.user_id = c.user_id AND m.collection_id = c.id
         LEFT JOIN games g ON g.id = m.game_id
              AND g.archived_at IS NULL AND g.deleted_at IS NULL
         WHERE c.user_id = ? AND c.deleted_at IS NULL
         ORDER BY c.name COLLATE NOCASE, c.id, m.added_at, m.rowid",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;

    let mut favourites = Collection {
        id: FAVOURITES.into(),
        name: FAVOURITES_NAME.into(),
        game_ids: Vec::new(),
    };
    let mut others: Vec<Collection> = Vec::new();
    for (id, name, game_id) in rows {
        if id == FAVOURITES {
            favourites.game_ids.extend(game_id);
            continue;
        }
        if others.last().is_none_or(|last| last.id != id) {
            others.push(Collection {
                id,
                name,
                game_ids: Vec::new(),
            });
        }
        if let Some(collection) = others.last_mut() {
            collection.game_ids.extend(game_id);
        }
    }
    others.insert(0, favourites);
    Ok(others)
}

/// Whether the collection exists (`Some(false)`: it was deleted).
async fn state_of(pool: &SqlitePool, user_id: &str, id: &str) -> Result<Option<bool>> {
    Ok(sqlx::query_scalar(
        "SELECT deleted_at IS NULL FROM collections WHERE user_id = ? AND id = ?",
    )
    .bind(user_id)
    .bind(id)
    .fetch_optional(pool)
    .await?)
}

/// Create the collection `id`, or rename it. `NotFound` if it was deleted.
pub async fn save(pool: &SqlitePool, user_id: &str, id: &str, name: &str) -> Result<Collection> {
    check_custom_id(id)?;
    let name = clean_name(name)?;
    // The limit is part of the insert, so parallel requests can't pass it.
    let done = sqlx::query(
        "INSERT INTO collections (user_id, id, name, created_at)
         SELECT ?1, ?2, ?3, ?4
         WHERE EXISTS (SELECT 1 FROM collections WHERE user_id = ?1 AND id = ?2)
            OR (SELECT COUNT(*) FROM collections
                WHERE user_id = ?1 AND deleted_at IS NULL AND id <> ?5) < ?6
         ON CONFLICT (user_id, id) DO UPDATE SET name = excluded.name
             WHERE collections.deleted_at IS NULL",
    )
    .bind(user_id)
    .bind(id)
    .bind(name)
    .bind(now())
    .bind(FAVOURITES)
    .bind(MAX_COLLECTIONS)
    .execute(pool)
    .await?;
    if done.rows_affected() == 0 {
        return Err(match state_of(pool, user_id, id).await? {
            Some(_) => Error::NotFound,
            None => Error::Conflict(format!(
                "you already have {MAX_COLLECTIONS} collections; delete one first"
            )),
        });
    }
    list(pool, user_id)
        .await?
        .into_iter()
        .find(|collection| collection.id == id)
        .ok_or(Error::NotFound)
}

/// Delete a collection. Unknown or already deleted ones are fine.
pub async fn delete(pool: &SqlitePool, user_id: &str, id: &str) -> Result<()> {
    check_custom_id(id)?;
    let mut tx = pool.begin().await?;
    let done = sqlx::query(
        "UPDATE collections SET deleted_at = ?, name = ''
         WHERE user_id = ? AND id = ? AND deleted_at IS NULL",
    )
    .bind(now())
    .bind(user_id)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() > 0 {
        sqlx::query("DELETE FROM collection_games WHERE user_id = ? AND collection_id = ?")
            .bind(user_id)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "DELETE FROM collections
             WHERE user_id = ?1 AND deleted_at IS NOT NULL AND id NOT IN (
                 SELECT id FROM collections WHERE user_id = ?1 AND deleted_at IS NOT NULL
                 ORDER BY deleted_at DESC, rowid DESC LIMIT ?2)",
        )
        .bind(user_id)
        .bind(KEEP_DELETED)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Add a game the player can see. Adding it again changes nothing.
pub async fn add_game(pool: &SqlitePool, user_id: &str, id: &str, game_id: &str) -> Result<()> {
    check_id(id)?;
    let visible: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM games WHERE id = ? AND archived_at IS NULL AND deleted_at IS NULL",
    )
    .bind(game_id)
    .fetch_optional(pool)
    .await?;
    if visible.is_none() {
        return Err(Error::NotFound);
    }
    if id == FAVOURITES {
        // Its row appears with the first favourite.
        sqlx::query(
            "INSERT INTO collections (user_id, id, name, created_at) VALUES (?, ?, '', ?)
             ON CONFLICT DO NOTHING",
        )
        .bind(user_id)
        .bind(FAVOURITES)
        .bind(now())
        .execute(pool)
        .await?;
    }
    let done = sqlx::query(
        "INSERT INTO collection_games (user_id, collection_id, game_id, added_at)
         SELECT ?1, ?2, ?3, ?4
         WHERE EXISTS (SELECT 1 FROM collections
                       WHERE user_id = ?1 AND id = ?2 AND deleted_at IS NULL)
           AND (SELECT COUNT(*) FROM collection_games
                WHERE user_id = ?1 AND collection_id = ?2) < ?5
         ON CONFLICT DO NOTHING",
    )
    .bind(user_id)
    .bind(id)
    .bind(game_id)
    .bind(now())
    .bind(MAX_GAMES)
    .execute(pool)
    .await?;
    if done.rows_affected() > 0 {
        return Ok(());
    }
    if state_of(pool, user_id, id).await? != Some(true) {
        return Err(Error::NotFound);
    }
    let member: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM collection_games
         WHERE user_id = ? AND collection_id = ? AND game_id = ?",
    )
    .bind(user_id)
    .bind(id)
    .bind(game_id)
    .fetch_optional(pool)
    .await?;
    match member {
        Some(_) => Ok(()),
        None => Err(Error::Conflict(format!(
            "this collection already has {MAX_GAMES} games"
        ))),
    }
}

/// Take a game out. Fine if it, or the collection, isn't there.
pub async fn remove_game(pool: &SqlitePool, user_id: &str, id: &str, game_id: &str) -> Result<()> {
    check_id(id)?;
    sqlx::query(
        "DELETE FROM collection_games
         WHERE user_id = ? AND collection_id = ? AND game_id = ?",
    )
    .bind(user_id)
    .bind(id)
    .bind(game_id)
    .execute(pool)
    .await?;
    Ok(())
}
