//! Users, browser sessions and invites.

pub mod guards;
pub mod password;
pub mod routes;
pub mod trash;

use serde::Serialize;
use sqlx::AssertSqlSafe;
use sqlx::{FromRow, SqliteConnection, SqlitePool};
use time::{Duration, OffsetDateTime};

use crate::error::{is_unique_violation, Error, Result};
use crate::util::{hash_token, new_id, now, random_token};

pub use guards::{AdminUser, CurrentUser, SESSION_COOKIE};

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct User {
    pub id: String,
    pub username: String,
    pub display_name: String,
    #[serde(skip)]
    pub password_hash: String,
    pub is_admin: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub disabled_at: Option<OffsetDateTime>,
}

impl User {
    pub fn is_disabled(&self) -> bool {
        self.disabled_at.is_some()
    }
}

#[derive(Debug, Clone)]
pub struct NewUser {
    pub username: String,
    pub display_name: Option<String>,
    pub password: String,
    pub is_admin: bool,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Invite {
    pub id: String,
    pub is_admin: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub used_at: Option<OffsetDateTime>,
    pub used_by_username: Option<String>,
}

const USER_COLUMNS: &str =
    "id, username, display_name, password_hash, is_admin, created_at, disabled_at";

// ---------------------------------------------------------------- users

pub fn validate_username(username: &str) -> Result<()> {
    let ok_len = (3..=32).contains(&username.len());
    let ok_chars = username
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    if ok_len && ok_chars {
        Ok(())
    } else {
        Err(Error::bad_request(
            "username must be 3-32 characters: letters, digits, '_', '-' or '.'",
        ))
    }
}

/// Validate and hash the input. Kept separate from the insert so the slow
/// hashing happens outside any database transaction.
async fn prepare_user(input: NewUser) -> Result<(NewUser, String)> {
    let username = input.username.trim().to_string();
    validate_username(&username)?;
    password::validate(&input.password)?;
    let display_name = input
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(&username)
        .chars()
        .take(64)
        .collect::<String>();
    let hash = password::hash(input.password.clone()).await?;
    Ok((
        NewUser {
            username,
            display_name: Some(display_name),
            ..input
        },
        hash,
    ))
}

async fn insert_user(conn: &mut SqliteConnection, user: &NewUser, hash: &str) -> Result<User> {
    let result = sqlx::query_as::<_, User>(AssertSqlSafe(format!(
        "INSERT INTO users (id, username, display_name, password_hash, is_admin, created_at)
         VALUES (?, ?, ?, ?, ?, ?) RETURNING {USER_COLUMNS}"
    )))
    .bind(new_id("usr"))
    .bind(&user.username)
    .bind(user.display_name.as_deref().unwrap_or(&user.username))
    .bind(hash)
    .bind(user.is_admin)
    .bind(now())
    .fetch_one(conn)
    .await;

    match result {
        Err(error) if is_unique_violation(&error) => {
            Err(Error::Conflict("that username is already taken".into()))
        }
        other => Ok(other?),
    }
}

pub async fn create_user(pool: &SqlitePool, input: NewUser) -> Result<User> {
    let (user, hash) = prepare_user(input).await?;
    let mut conn = pool.acquire().await?;
    insert_user(&mut conn, &user, &hash).await
}

pub async fn user_count(pool: &SqlitePool) -> Result<i64> {
    Ok(sqlx::query_scalar("SELECT COUNT(*) FROM users")
        .fetch_one(pool)
        .await?)
}

pub async fn find_user(pool: &SqlitePool, id: &str) -> Result<Option<User>> {
    Ok(sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {USER_COLUMNS} FROM users WHERE id = ?"
    )))
    .bind(id)
    .fetch_optional(pool)
    .await?)
}

pub async fn find_user_by_username(pool: &SqlitePool, username: &str) -> Result<Option<User>> {
    Ok(sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {USER_COLUMNS} FROM users WHERE username = ?"
    )))
    .bind(username.trim())
    .fetch_optional(pool)
    .await?)
}

pub async fn list_users(pool: &SqlitePool) -> Result<Vec<User>> {
    Ok(sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {USER_COLUMNS} FROM users WHERE deleted_at IS NULL ORDER BY username"
    )))
    .fetch_all(pool)
    .await?)
}

/// Check a username/password pair. Wrong username and wrong password are
/// indistinguishable to the caller (same error, same timing).
pub async fn authenticate(pool: &SqlitePool, username: &str, password: &str) -> Result<User> {
    let Some(user) = find_user_by_username(pool, username).await? else {
        password::verify_dummy(password.to_string()).await;
        return Err(Error::Unauthorized);
    };
    if !password::verify(password.to_string(), user.password_hash.clone()).await? {
        return Err(Error::Unauthorized);
    }
    if user.is_disabled() {
        return Err(Error::Forbidden);
    }
    Ok(user)
}

pub async fn set_password(pool: &SqlitePool, user_id: &str, new_password: &str) -> Result<()> {
    password::validate(new_password)?;
    let hash = password::hash(new_password.to_string()).await?;
    let mut tx = pool.begin().await?;
    let updated = sqlx::query("UPDATE users SET password_hash = ? WHERE id = ?")
        .bind(hash)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    if updated.rows_affected() == 0 {
        return Err(Error::NotFound);
    }
    // A password change logs out every browser session.
    sqlx::query("DELETE FROM sessions WHERE user_id = ?")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn set_admin(pool: &SqlitePool, user_id: &str, is_admin: bool) -> Result<()> {
    let done = sqlx::query("UPDATE users SET is_admin = ? WHERE id = ?")
        .bind(is_admin)
        .bind(user_id)
        .execute(pool)
        .await?;
    if done.rows_affected() == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// Disabling also kills the user's sessions and revokes their clients.
pub async fn set_disabled(pool: &SqlitePool, user_id: &str, disabled: bool) -> Result<()> {
    let mut tx = pool.begin().await?;
    let updated = sqlx::query("UPDATE users SET disabled_at = ? WHERE id = ?")
        .bind(disabled.then(now))
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    if updated.rows_affected() == 0 {
        return Err(Error::NotFound);
    }
    if disabled {
        sqlx::query("DELETE FROM sessions WHERE user_id = ?")
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE clients SET revoked_at = ? WHERE user_id = ? AND revoked_at IS NULL")
            .bind(now())
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

// ------------------------------------------------------------- sessions

/// Create a session and return the raw token for the cookie.
pub async fn create_session(pool: &SqlitePool, user_id: &str, ttl_days: i64) -> Result<String> {
    let token = random_token();
    let created = now();
    sqlx::query(
        "INSERT INTO sessions (token_hash, user_id, created_at, expires_at) VALUES (?, ?, ?, ?)",
    )
    .bind(hash_token(&token))
    .bind(user_id)
    .bind(created)
    .bind(created + Duration::days(ttl_days))
    .execute(pool)
    .await?;
    Ok(token)
}

/// Resolve a session cookie to an active (not disabled) user.
pub async fn user_for_session(pool: &SqlitePool, token: &str) -> Result<Option<User>> {
    let columns = USER_COLUMNS
        .split(", ")
        .map(|column| format!("u.{column}"))
        .collect::<Vec<_>>()
        .join(", ");
    Ok(sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {columns} FROM sessions s JOIN users u ON u.id = s.user_id
         WHERE s.token_hash = ? AND s.expires_at > ? AND u.disabled_at IS NULL"
    )))
    .bind(hash_token(token))
    .bind(now())
    .fetch_optional(pool)
    .await?)
}

pub async fn delete_session(pool: &SqlitePool, token: &str) -> Result<()> {
    sqlx::query("DELETE FROM sessions WHERE token_hash = ?")
        .bind(hash_token(token))
        .execute(pool)
        .await?;
    Ok(())
}

/// Remove expired sessions and pairing requests. Called periodically.
pub async fn prune_expired(pool: &SqlitePool) -> Result<()> {
    let now = now();
    sqlx::query("DELETE FROM sessions WHERE expires_at <= ?")
        .bind(now)
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM client_auth_requests WHERE expires_at <= ?")
        .bind(now)
        .execute(pool)
        .await?;
    Ok(())
}

// -------------------------------------------------------------- invites

/// Create an invite and return the raw token (shown once).
pub async fn create_invite(
    pool: &SqlitePool,
    created_by: Option<&str>,
    is_admin: bool,
    ttl_days: i64,
) -> Result<String> {
    let token = random_token();
    let created = now();
    sqlx::query(
        "INSERT INTO invites (id, token_hash, is_admin, created_by_user_id, created_at, expires_at)
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(new_id("inv"))
    .bind(hash_token(&token))
    .bind(is_admin)
    .bind(created_by)
    .bind(created)
    .bind(created + Duration::days(ttl_days))
    .execute(pool)
    .await?;
    Ok(token)
}

pub fn invite_url(public_url: &str, token: &str) -> String {
    format!("{public_url}/register?token={token}")
}

/// True if the invite exists, is unused and unexpired.
pub async fn invite_is_valid(pool: &SqlitePool, token: &str) -> Result<bool> {
    let found: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM invites WHERE token_hash = ? AND used_at IS NULL AND expires_at > ?",
    )
    .bind(hash_token(token))
    .bind(now())
    .fetch_optional(pool)
    .await?;
    Ok(found.is_some())
}

/// Atomically consume an invite and create the account it grants.
pub async fn redeem_invite(pool: &SqlitePool, token: &str, input: NewUser) -> Result<User> {
    let (prepared, hash) = prepare_user(input).await?;

    let mut tx = pool.begin().await?;
    let claimed: Option<(String, bool)> = sqlx::query_as(
        "UPDATE invites SET used_at = ?
         WHERE token_hash = ? AND used_at IS NULL AND expires_at > ?
         RETURNING id, is_admin",
    )
    .bind(now())
    .bind(hash_token(token))
    .bind(now())
    .fetch_optional(&mut *tx)
    .await?;
    let Some((invite_id, is_admin)) = claimed else {
        return Err(Error::bad_request(
            "this invite is invalid, used or expired",
        ));
    };

    let user = insert_user(
        &mut tx,
        &NewUser {
            is_admin,
            ..prepared
        },
        &hash,
    )
    .await?;
    sqlx::query("UPDATE invites SET used_by_user_id = ? WHERE id = ?")
        .bind(&user.id)
        .bind(&invite_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(user)
}

pub async fn list_invites(pool: &SqlitePool) -> Result<Vec<Invite>> {
    Ok(sqlx::query_as(
        "SELECT i.id, i.is_admin, i.created_at, i.expires_at, i.used_at,
                u.username AS used_by_username
         FROM invites i LEFT JOIN users u ON u.id = i.used_by_user_id
         ORDER BY i.created_at DESC LIMIT 50",
    )
    .fetch_all(pool)
    .await?)
}

pub async fn delete_invite(pool: &SqlitePool, id: &str) -> Result<()> {
    sqlx::query("DELETE FROM invites WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Validate a post-login redirect target: same-site absolute paths only.
pub fn safe_next(next: Option<&str>) -> String {
    match next {
        Some(path) if path.starts_with('/') && !path.starts_with("//") && !path.contains('\\') => {
            path.to_string()
        }
        _ => "/".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_next_blocks_open_redirects() {
        assert_eq!(safe_next(Some("/games/x")), "/games/x");
        assert_eq!(safe_next(Some("//evil.com")), "/");
        assert_eq!(safe_next(Some("https://evil.com")), "/");
        assert_eq!(safe_next(Some("/\\evil.com")), "/");
        assert_eq!(safe_next(None), "/");
    }

    #[test]
    fn username_rules() {
        assert!(validate_username("alice").is_ok());
        assert!(validate_username("al").is_err());
        assert!(validate_username("al ice").is_err());
    }
}
