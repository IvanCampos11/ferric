//! Desktop clients and the device-pairing flow.
//!
//! 1. Client calls `pair/start` → gets a short `user_code` + secret `poll_token`.
//! 2. User opens `/device` in a signed-in browser, enters the code, approves.
//! 3. Client polls `pair/poll` with its poll token → receives a long-lived
//!    client token (shown once; only its hash is stored).

pub mod api;
pub mod info;
pub mod routes;

use serde::Serialize;
use sqlx::AssertSqlSafe;
use sqlx::{FromRow, SqlitePool};
use time::{Duration, OffsetDateTime};

use crate::auth::{self, User};
use crate::error::{is_unique_violation, Error, Result};
use crate::library::Platform;
use crate::util::{hash_token, new_id, normalize_user_code, now, random_token, user_code};

pub const PAIRING_TTL_MINUTES: i64 = 10;
pub const POLL_INTERVAL_SECONDS: u64 = 5;

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Client {
    pub id: String,
    pub user_id: String,
    pub name: String,
    pub platform: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_seen_at: Option<OffsetDateTime>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct PairingRequest {
    pub id: String,
    pub user_code: String,
    pub client_name: String,
    pub platform: String,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
}

pub struct StartedPairing {
    pub user_code: String,
    pub poll_token: String,
    pub expires_at: OffsetDateTime,
}

pub enum PollOutcome {
    Pending,
    Approved { client_id: String, token: String },
}

const CLIENT_COLUMNS: &str = "id, user_id, name, platform, created_at, last_seen_at";

fn clean_client_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(Error::bad_request(
            "client name must be 1-64 printable characters",
        ));
    }
    Ok(name.to_string())
}

pub async fn start_pairing(
    pool: &SqlitePool,
    name: &str,
    platform: &str,
) -> Result<StartedPairing> {
    let name = clean_client_name(name)?;
    let platform =
        Platform::parse(platform).ok_or_else(|| Error::bad_request("unknown platform"))?;
    let poll_token = random_token();
    let created = now();
    let expires_at = created + Duration::minutes(PAIRING_TTL_MINUTES);

    // User codes are short; retry on the (rare) collision.
    for _ in 0..5 {
        let code = user_code();
        let result = sqlx::query(
            "INSERT INTO client_auth_requests
                (id, user_code, poll_token_hash, client_name, platform, created_at, expires_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(new_id("pair"))
        .bind(&code)
        .bind(hash_token(&poll_token))
        .bind(&name)
        .bind(platform.as_str())
        .bind(created)
        .bind(expires_at)
        .execute(pool)
        .await;

        match result {
            Ok(_) => {
                return Ok(StartedPairing {
                    user_code: code,
                    poll_token,
                    expires_at,
                })
            }
            Err(error) if is_unique_violation(&error) => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err(Error::Internal("could not allocate a pairing code".into()))
}

/// A pending, unexpired, not-yet-approved request for this code.
pub async fn find_pairing(pool: &SqlitePool, code: &str) -> Result<Option<PairingRequest>> {
    Ok(sqlx::query_as(
        "SELECT id, user_code, client_name, platform, expires_at FROM client_auth_requests
         WHERE user_code = ? AND approved_at IS NULL AND expires_at > ?",
    )
    .bind(normalize_user_code(code))
    .bind(now())
    .fetch_optional(pool)
    .await?)
}

pub async fn approve_pairing(pool: &SqlitePool, code: &str, user_id: &str) -> Result<()> {
    let done = sqlx::query(
        "UPDATE client_auth_requests SET approved_by_user_id = ?, approved_at = ?
         WHERE user_code = ? AND approved_at IS NULL AND expires_at > ?",
    )
    .bind(user_id)
    .bind(now())
    .bind(normalize_user_code(code))
    .bind(now())
    .execute(pool)
    .await?;
    if done.rows_affected() == 0 {
        return Err(Error::bad_request("that code is invalid or has expired"));
    }
    Ok(())
}

pub async fn deny_pairing(pool: &SqlitePool, code: &str) -> Result<()> {
    sqlx::query("DELETE FROM client_auth_requests WHERE user_code = ? AND approved_at IS NULL")
        .bind(normalize_user_code(code))
        .execute(pool)
        .await?;
    Ok(())
}

/// Exchange an approved pairing request for a client token (exactly once).
pub async fn poll_pairing(pool: &SqlitePool, poll_token: &str) -> Result<PollOutcome> {
    let poll_hash = hash_token(poll_token);

    // Claim an approved request with a write first. (Reading and then
    // writing in one SQLite transaction can fail with SQLITE_BUSY if another
    // connection commits in between; starting with the write avoids that.)
    let mut tx = pool.begin().await?;
    let claimed: Option<(String, String, String)> = sqlx::query_as(
        "DELETE FROM client_auth_requests
         WHERE poll_token_hash = ? AND expires_at > ? AND approved_by_user_id IS NOT NULL
         RETURNING client_name, platform, approved_by_user_id",
    )
    .bind(&poll_hash)
    .bind(now())
    .fetch_optional(&mut *tx)
    .await?;

    let Some((name, platform, user_id)) = claimed else {
        tx.rollback().await?;
        let pending: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM client_auth_requests WHERE poll_token_hash = ? AND expires_at > ?",
        )
        .bind(&poll_hash)
        .bind(now())
        .fetch_optional(pool)
        .await?;
        return match pending {
            Some(_) => Ok(PollOutcome::Pending),
            None => Err(Error::NotFound),
        };
    };

    let token = random_token();
    let client_id = new_id("cli");
    sqlx::query(
        "INSERT INTO clients (id, user_id, name, platform, token_hash, created_at)
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(&client_id)
    .bind(&user_id)
    .bind(&name)
    .bind(&platform)
    .bind(hash_token(&token))
    .bind(now())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    tracing::info!(%client_id, %name, "client paired");
    Ok(PollOutcome::Approved { client_id, token })
}

/// Resolve a client bearer token to an active client and its (enabled) user.
pub async fn authenticate(pool: &SqlitePool, token: &str) -> Result<Option<(Client, User)>> {
    let client: Option<Client> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {CLIENT_COLUMNS} FROM clients WHERE token_hash = ? AND revoked_at IS NULL"
    )))
    .bind(hash_token(token))
    .fetch_optional(pool)
    .await?;
    let Some(client) = client else {
        return Ok(None);
    };
    let Some(user) = auth::find_user(pool, &client.user_id).await? else {
        return Ok(None);
    };
    if user.is_disabled() {
        return Ok(None);
    }

    // Throttled so chunk downloads don't write on every request.
    let stale_before = now() - Duration::minutes(5);
    sqlx::query(
        "UPDATE clients SET last_seen_at = ? WHERE id = ? AND (last_seen_at IS NULL OR last_seen_at < ?)",
    )
    .bind(now())
    .bind(&client.id)
    .bind(stale_before)
    .execute(pool)
    .await?;

    Ok(Some((client, user)))
}

pub async fn list_for_user(pool: &SqlitePool, user_id: &str) -> Result<Vec<Client>> {
    Ok(sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {CLIENT_COLUMNS} FROM clients WHERE user_id = ? AND revoked_at IS NULL
         ORDER BY created_at DESC"
    )))
    .bind(user_id)
    .fetch_all(pool)
    .await?)
}

/// Revoke a client owned by `user_id`.
pub async fn revoke(pool: &SqlitePool, id: &str, user_id: &str) -> Result<()> {
    let done = sqlx::query(
        "UPDATE clients SET revoked_at = ? WHERE id = ? AND user_id = ? AND revoked_at IS NULL",
    )
    .bind(now())
    .bind(id)
    .bind(user_id)
    .execute(pool)
    .await?;
    if done.rows_affected() == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}
