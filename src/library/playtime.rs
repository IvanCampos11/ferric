//! Play sessions reported by clients and the stats derived from them.

use super::*;

/// How far a client's clock may run ahead of the server's.
const CLOCK_SKEW: time::Duration = time::Duration::minutes(5);
/// Offline clients can report sessions this old.
const MAX_SESSION_AGE: time::Duration = time::Duration::days(366);
const MAX_SESSION_SECONDS: i64 = 7 * 24 * 3600;

pub struct PlaySession<'a> {
    pub game_id: &'a str,
    pub started_at: OffsetDateTime,
    pub duration_seconds: i64,
    /// Random id chosen by the client; repeated reports with the same id
    /// are only counted once.
    pub client_session_id: Option<&'a str>,
}

pub async fn record_play_session(
    pool: &SqlitePool,
    user_id: &str,
    client_id: Option<&str>,
    session: PlaySession<'_>,
) -> Result<()> {
    if !(0..=MAX_SESSION_SECONDS).contains(&session.duration_seconds) {
        return Err(Error::bad_request(
            "duration_seconds must be between 0 and 7 days",
        ));
    }
    let now = now();
    let ended_at = session.started_at + time::Duration::seconds(session.duration_seconds);
    if ended_at > now + CLOCK_SKEW {
        return Err(Error::bad_request(
            "this session ends in the future; check the device's clock",
        ));
    }
    if session.started_at < now - MAX_SESSION_AGE {
        return Err(Error::bad_request(
            "sessions older than a year can't be reported",
        ));
    }
    if let Some(id) = session.client_session_id {
        let valid = (1..=64).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if !valid {
            return Err(Error::bad_request(
                "session_id must be 1-64 letters, digits, '-' or '_'",
            ));
        }
    }

    let result = sqlx::query(
        "INSERT INTO play_sessions
             (id, user_id, game_id, client_id, started_at, duration_seconds, client_session_id)
         VALUES (?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT DO NOTHING",
    )
    .bind(new_id("play"))
    .bind(user_id)
    .bind(session.game_id)
    .bind(client_id)
    .bind(
        session
            .started_at
            .replace_nanosecond(0)
            .unwrap_or(session.started_at),
    )
    .bind(session.duration_seconds)
    .bind(session.client_session_id)
    .execute(pool)
    .await;
    match result {
        Err(sqlx::Error::Database(db)) if db.is_foreign_key_violation() => Err(Error::NotFound),
        other => {
            other?;
            Ok(())
        }
    }
}

/// One user's playtime for one game.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Playtime {
    pub total_seconds: i64,
    pub sessions: i64,
    /// When the most recent session ended.
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_played_at: Option<OffsetDateTime>,
}

/// Playtime per game for one user.
pub async fn playtime_by_game(
    pool: &SqlitePool,
    user_id: &str,
) -> Result<HashMap<String, Playtime>> {
    let rows: Vec<(String, i64, i64, Option<i64>)> = sqlx::query_as(
        "SELECT game_id, SUM(duration_seconds), COUNT(*),
                MAX(unixepoch(started_at) + duration_seconds)
         FROM play_sessions WHERE user_id = ? GROUP BY game_id",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(game_id, total_seconds, sessions, last)| {
            let last_played_at = last.and_then(|ts| OffsetDateTime::from_unix_timestamp(ts).ok());
            (
                game_id,
                Playtime {
                    total_seconds,
                    sessions,
                    last_played_at,
                },
            )
        })
        .collect())
}

/// Everyone's playtime for a game, for the admin page.
#[derive(Debug, Clone, Default, Serialize)]
pub struct GamePlayStats {
    pub total_seconds: i64,
    pub players: i64,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_played_at: Option<OffsetDateTime>,
}

pub async fn play_stats_by_game(pool: &SqlitePool) -> Result<HashMap<String, GamePlayStats>> {
    let rows: Vec<(String, i64, i64, Option<i64>)> = sqlx::query_as(
        "SELECT game_id, SUM(duration_seconds), COUNT(DISTINCT user_id),
                MAX(unixepoch(started_at) + duration_seconds)
         FROM play_sessions GROUP BY game_id",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(game_id, total_seconds, players, last)| {
            let last_played_at = last.and_then(|ts| OffsetDateTime::from_unix_timestamp(ts).ok());
            (
                game_id,
                GamePlayStats {
                    total_seconds,
                    players,
                    last_played_at,
                },
            )
        })
        .collect())
}

/// Per-user totals for one game, most played first, for the admin page.
#[derive(Debug, Clone, Serialize, FromRow)]
pub struct PlayerStats {
    pub username: String,
    pub display_name: String,
    pub total_seconds: i64,
    pub sessions: i64,
}

pub async fn players_of_game(pool: &SqlitePool, game_id: &str) -> Result<Vec<PlayerStats>> {
    Ok(sqlx::query_as(
        "SELECT u.username, u.display_name, SUM(p.duration_seconds) AS total_seconds,
                COUNT(*) AS sessions
         FROM play_sessions p JOIN users u ON u.id = p.user_id
         WHERE p.game_id = ?
         GROUP BY p.user_id ORDER BY total_seconds DESC",
    )
    .bind(game_id)
    .fetch_all(pool)
    .await?)
}
