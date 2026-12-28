//! The admin overview: totals, what needs attention, recent activity.

use rocket::request::FlashMessage;
use rocket::{get, State};
use rocket_dyn_templates::{context, Template};
use serde::Serialize;
use sqlx::{FromRow, SqlitePool};

use super::game_url;
use crate::auth::AdminUser;
use crate::error::Result;
use crate::state::AppState;
use crate::util::now;
use crate::web::flash_view;

#[derive(Serialize, Default)]
struct Totals {
    games: i64,
    archived_games: i64,
    versions_ready: i64,
    versions_pending: i64,
    users: i64,
    devices: i64,
    uploads: i64,
    playtime_total: i64,
    playtime_week: i64,
    game_bytes: i64,
    save_bytes: i64,
    save_snapshots: i64,
}

/// Something an admin should look at, with a link to fix it.
#[derive(Serialize)]
struct Attention {
    /// "error" or "warning".
    level: &'static str,
    title: String,
    detail: Option<String>,
    href: String,
}

#[derive(Serialize, FromRow)]
struct RecentVersion {
    game_id: String,
    game_title: String,
    name: String,
    platform: String,
    manifest_status: String,
    #[serde(with = "time::serde::rfc3339")]
    created_at: time::OffsetDateTime,
}

#[derive(Serialize, FromRow)]
struct TopGame {
    game_id: String,
    title: String,
    seconds: i64,
    players: i64,
}

async fn scalar(pool: &SqlitePool, sql: &'static str) -> Result<i64> {
    Ok(sqlx::query_scalar(sql).fetch_one(pool).await?)
}

#[get("/admin")]
pub async fn overview(
    state: &State<AppState>,
    admin: AdminUser,
    flash: Option<FlashMessage<'_>>,
) -> Result<Template> {
    let pool = &state.pool;
    let week_ago = now() - time::Duration::days(7);
    let totals = Totals {
        games: scalar(pool, "SELECT COUNT(*) FROM games WHERE archived_at IS NULL AND deleted_at IS NULL").await?,
        archived_games: scalar(pool, "SELECT COUNT(*) FROM games WHERE archived_at IS NOT NULL AND deleted_at IS NULL",
        )
            .await?,
        versions_ready: scalar(
            pool,
            "SELECT COUNT(*) FROM game_versions WHERE manifest_status = 'ready'",
        )
        .await?,
        versions_pending: scalar(
            pool,
            "SELECT COUNT(*) FROM game_versions WHERE manifest_status = 'pending'",
        )
        .await?,
        users: scalar(pool, "SELECT COUNT(*) FROM users WHERE disabled_at IS NULL").await?,
        devices: scalar(pool, "SELECT COUNT(*) FROM clients WHERE revoked_at IS NULL").await?,
        uploads: scalar(pool, "SELECT COUNT(*) FROM uploads").await?,
        playtime_total: scalar(
            pool,
            "SELECT COALESCE(SUM(duration_seconds), 0) FROM play_sessions",
        )
        .await?,
        playtime_week: sqlx::query_scalar(
            "SELECT COALESCE(SUM(duration_seconds), 0) FROM play_sessions WHERE started_at >= ?",
        )
        .bind(week_ago)
        .fetch_one(pool)
        .await?,
        game_bytes: scalar(
            pool,
            "SELECT COALESCE(SUM(total_size), 0) FROM game_versions WHERE manifest_status = 'ready'",
        )
        .await?,
        save_bytes: scalar(pool, "SELECT COALESCE(SUM(size), 0) FROM save_snapshots").await?,
        save_snapshots: scalar(pool, "SELECT COUNT(*) FROM save_snapshots").await?,
    };

    let mut attention = Vec::new();
    let failed: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT g.id, g.title, v.name, v.manifest_error FROM game_versions v
         JOIN games g ON g.id = v.game_id WHERE v.manifest_status = 'failed' ORDER BY g.title",
    )
    .fetch_all(pool)
    .await?;
    for (game_id, title, name, error) in failed {
        attention.push(Attention {
            level: "error",
            title: format!("{title} {name}: indexing failed"),
            detail: error,
            href: game_url(&game_id, "versions"),
        });
    }
    let copy_failed: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT g.id, g.title, v.name, v.content_error FROM game_versions v
         JOIN games g ON g.id = v.game_id WHERE v.content_error IS NOT NULL ORDER BY g.title",
    )
    .fetch_all(pool)
    .await?;
    for (game_id, title, name, error) in copy_failed {
        attention.push(Attention {
            level: "error",
            title: format!("{title} {name}: copying into storage failed"),
            detail: error,
            href: game_url(&game_id, "versions"),
        });
    }
    let no_versions: Vec<(String, String)> = sqlx::query_as(
        "SELECT g.id, g.title FROM games g
         WHERE g.archived_at IS NULL AND g.deleted_at IS NULL AND NOT EXISTS (
             SELECT 1 FROM game_versions v WHERE v.game_id = g.id AND v.manifest_status = 'ready'
                 AND v.damaged = 0)
         ORDER BY g.title",
    )
    .fetch_all(pool)
    .await?;
    for (game_id, title) in no_versions {
        attention.push(Attention {
            level: "warning",
            title: format!("{title} has no downloadable version"),
            detail: Some("Players can't install it yet.".into()),
            href: game_url(&game_id, "versions"),
        });
    }
    let metadata_failed: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT id, title, metadata_error FROM games WHERE metadata_status = 'failed' ORDER BY title",
    )
    .fetch_all(pool)
    .await?;
    for (game_id, title, error) in metadata_failed {
        attention.push(Attention {
            level: "warning",
            title: format!("{title}: metadata lookup failed"),
            detail: error,
            href: game_url(&game_id, "details"),
        });
    }
    let integrity: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT i.kind, i.title, i.detail, v.game_id FROM integrity_issues i
         LEFT JOIN game_versions v ON i.kind = 'version' AND v.id = i.target
         ORDER BY i.kind, i.title",
    )
    .fetch_all(pool)
    .await?;
    for (kind, title, detail, game_id) in integrity {
        let level = if kind == "artwork" {
            "warning"
        } else {
            "error"
        };
        attention.push(Attention {
            level,
            title: format!("{title}: integrity problem"),
            detail: Some(detail),
            href: match game_id {
                Some(game_id) => game_url(&game_id, "versions"),
                None => "/admin/storage#integrity".into(),
            },
        });
    }
    attention.extend(backup_attention(state));
    let last_scan = state
        .last_scan
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    if let Some(scan) = &last_scan {
        if !scan.errors.is_empty() {
            attention.push(Attention {
                level: "error",
                title: format!(
                    "The last library scan found {} problem(s)",
                    scan.errors.len()
                ),
                detail: scan.errors.first().cloned(),
                href: "/admin/libraries".into(),
            });
        }
        if scan.needs_attention > 0 {
            attention.push(Attention {
                level: "warning",
                title: format!(
                    "{} folder(s) or file(s) waiting for a manual import",
                    scan.needs_attention
                ),
                detail: None,
                href: "/admin/libraries".into(),
            });
        }
    }

    let recent: Vec<RecentVersion> = sqlx::query_as(
        "SELECT g.id AS game_id, g.title AS game_title, v.name, v.platform, v.manifest_status,
                v.created_at
         FROM game_versions v JOIN games g ON g.id = v.game_id
         ORDER BY v.created_at DESC LIMIT 6",
    )
    .fetch_all(pool)
    .await?;
    let top: Vec<TopGame> = sqlx::query_as(
        "SELECT g.id AS game_id, g.title, SUM(p.duration_seconds) AS seconds,
                COUNT(DISTINCT p.user_id) AS players
         FROM play_sessions p JOIN games g ON g.id = p.game_id
         WHERE p.started_at >= ?
         GROUP BY g.id ORDER BY seconds DESC LIMIT 5",
    )
    .bind(now() - time::Duration::days(30))
    .fetch_all(pool)
    .await?;

    Ok(Template::render(
        "admin/overview",
        context! {
            title: "Overview",
            section: "overview",
            user: &admin.0,
            totals,
            attention,
            recent,
            top,
            last_scan,
            flash: flash_view(flash),
        },
    ))
}

/// Database backups that wouldn't survive losing this server's disk.
fn backup_attention(state: &AppState) -> Option<Attention> {
    let (level, title, detail) = if state.config.backup.interval_hours == 0 {
        (
            "error",
            "Automatic database backups are off",
            "Without them, a dead disk loses every account, game record and cloud save \
             history. Set [backup] interval_hours and send backups to an S3 bucket.",
        )
    } else if state.stores.backups().id() == crate::storage::LOCAL {
        (
            "warning",
            "Database backups stay on this server",
            "They sit next to the database, so a dead disk takes both. Add an S3 bucket \
             (or a folder on another disk) and choose it for backups.",
        )
    } else {
        return None;
    };
    Some(Attention {
        level,
        title: title.into(),
        detail: Some(detail.into()),
        href: "/admin/storage".into(),
    })
}
