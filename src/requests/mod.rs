//! Game requests: players ask for a game, admins answer.
//!
//! A request belongs to the user who made it. Players only ever read their
//! own; changing the status or deleting is for admins (`admin::requests`).
//! Requests of users in the trash are hidden until the account is restored,
//! and removed with it.

pub mod routes;

use serde::Serialize;
use sqlx::{FromRow, SqlitePool};
use time::OffsetDateTime;

use crate::error::{Error, Result};
use crate::util::{new_id, now};

/// Longest title, in characters.
pub const MAX_TITLE: usize = 100;
/// Longest note, in characters.
pub const MAX_NOTE: usize = 500;
/// Open requests one user can have at a time.
pub const MAX_OPEN: i64 = 10;
/// Most requests listed on one page.
const PAGE_LIMIT: i64 = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Open,
    Added,
    Declined,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Open => "open",
            Status::Added => "added",
            Status::Declined => "declined",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        [Status::Open, Status::Added, Status::Declined]
            .into_iter()
            .find(|status| status.as_str() == value)
    }
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct GameRequest {
    pub id: String,
    /// Who asked.
    pub username: String,
    pub title: String,
    pub note: Option<String>,
    /// `open`, `added` or `declined`.
    pub status: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// Trim and check what a player typed. Returns the title and the note, if any.
fn clean(title: &str, note: &str) -> Result<(String, Option<String>)> {
    let title = title.trim();
    if title.is_empty() {
        return Err(Error::bad_request("Enter the name of the game."));
    }
    if title.chars().count() > MAX_TITLE || title.chars().any(char::is_control) {
        return Err(Error::bad_request(format!(
            "The title must be one line of at most {MAX_TITLE} characters."
        )));
    }
    // Browsers send line breaks as CRLF; count them once.
    let note = note.replace("\r\n", "\n");
    let note = note.trim();
    if note.chars().count() > MAX_NOTE {
        return Err(Error::bad_request(format!(
            "The note can be at most {MAX_NOTE} characters."
        )));
    }
    let note = (!note.is_empty()).then(|| note.to_string());
    Ok((title.to_string(), note))
}

/// Add an open request, unless the user already has [`MAX_OPEN`] of them.
pub async fn create(pool: &SqlitePool, user_id: &str, title: &str, note: &str) -> Result<()> {
    let (title, note) = clean(title, note)?;
    let created = now();
    // One statement, so parallel submissions can't get past the limit.
    let done = sqlx::query(
        "INSERT INTO game_requests (id, user_id, title, note, created_at, updated_at)
         SELECT ?, ?, ?, ?, ?, ?
         WHERE (SELECT COUNT(*) FROM game_requests
                WHERE user_id = ? AND status = 'open') < ?",
    )
    .bind(new_id("req"))
    .bind(user_id)
    .bind(title)
    .bind(note)
    .bind(created)
    .bind(created)
    .bind(user_id)
    .bind(MAX_OPEN)
    .execute(pool)
    .await?;
    if done.rows_affected() == 0 {
        return Err(Error::Conflict(format!(
            "You already have {MAX_OPEN} open requests. Wait until one is answered."
        )));
    }
    Ok(())
}

/// A user's own requests, newest first.
pub async fn list_for_user(pool: &SqlitePool, user_id: &str) -> Result<Vec<GameRequest>> {
    Ok(sqlx::query_as(
        "SELECT r.id, u.username, r.title, r.note, r.status, r.created_at
         FROM game_requests r JOIN users u ON u.id = r.user_id
         WHERE r.user_id = ?
         ORDER BY r.created_at DESC, r.rowid DESC LIMIT ?",
    )
    .bind(user_id)
    .bind(PAGE_LIMIT)
    .fetch_all(pool)
    .await?)
}

/// How many open requests a user has.
pub async fn open_count(pool: &SqlitePool, user_id: &str) -> Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT COUNT(*) FROM game_requests WHERE user_id = ? AND status = 'open'",
    )
    .bind(user_id)
    .fetch_one(pool)
    .await?)
}

/// Everyone's requests with one status, newest first.
pub async fn list_by_status(pool: &SqlitePool, status: Status) -> Result<Vec<GameRequest>> {
    Ok(sqlx::query_as(
        "SELECT r.id, u.username, r.title, r.note, r.status, r.created_at
         FROM game_requests r JOIN users u ON u.id = r.user_id
         WHERE r.status = ? AND u.deleted_at IS NULL
         ORDER BY r.created_at DESC, r.rowid DESC LIMIT ?",
    )
    .bind(status.as_str())
    .bind(PAGE_LIMIT)
    .fetch_all(pool)
    .await?)
}

pub async fn set_status(pool: &SqlitePool, id: &str, status: Status) -> Result<()> {
    let done = sqlx::query("UPDATE game_requests SET status = ?, updated_at = ? WHERE id = ?")
        .bind(status.as_str())
        .bind(now())
        .bind(id)
        .execute(pool)
        .await?;
    if done.rows_affected() == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

pub async fn delete(pool: &SqlitePool, id: &str) -> Result<()> {
    let done = sqlx::query("DELETE FROM game_requests WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    if done.rows_affected() == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_is_trimmed_and_limited() {
        assert_eq!(
            clean("  Some Game ", " \r\n ").unwrap(),
            ("Some Game".into(), None)
        );
        assert!(clean("   ", "").is_err());
        assert!(clean("two\nlines", "").is_err());
        assert!(clean(&"é".repeat(MAX_TITLE), "").is_ok());
        assert!(clean(&"é".repeat(MAX_TITLE + 1), "").is_err());
        assert!(clean("a", &"a\r\n".repeat(MAX_NOTE / 2)).is_ok());
        assert!(clean("a", &"a".repeat(MAX_NOTE + 1)).is_err());
    }
}
