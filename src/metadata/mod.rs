//! Automatic game metadata: descriptions, artwork and save locations.
//!
//! Sources (all free; only SteamGridDB needs an API key):
//! * PCGamingWiki: finds the game, developers/genres/release date, the Steam
//!   app id, a cover fallback, and save-game locations.
//! * Steam store: description and artwork, when a Steam app id is known.
//! * Wikipedia: console games (searched with the console's name), and the
//!   gaps PCGamingWiki and Steam leave for PC games.
//! * libretro-thumbnails: console box art and screenshots, matched by the
//!   ROM's file name.
//! * SteamGridDB (optional, needs an API key): covers and banners for any
//!   game, preferred over the others' when configured.
//!
//! The sources are pluggable: see [`provider`] for the traits and the order
//! they run in.
//!
//! Lookups run on a background queue, one game at a time, with a pause
//! between jobs to be polite to both services.

pub mod artwork_key;
pub mod config;
pub mod libretro;
pub mod pcgw;
pub mod provider;
mod sources;
pub mod steam;
pub mod steamgriddb;
pub mod wikipedia;

use std::sync::Arc;
use std::time::Duration;

use sqlx::SqlitePool;
use tokio::sync::mpsc;

use crate::assets;
use crate::config::Config;
use crate::error::Result;
use crate::library::{self, Game, ImageKind, SaveLocation};
use crate::storage::Stores;
use crate::util::now;

const USER_AGENT: &str = concat!(
    "Ferric/",
    env!("CARGO_PKG_VERSION"),
    " (self-hosted game server)"
);
const PAUSE_BETWEEN_JOBS: Duration = Duration::from_secs(1);
const COVER_WIDTH: u32 = 600;

struct Job {
    game_id: String,
    overwrite: bool,
}

#[derive(Clone)]
pub struct MetadataQueue {
    sender: Option<mpsc::UnboundedSender<Job>>,
}

impl MetadataQueue {
    pub fn disabled() -> Self {
        Self { sender: None }
    }

    pub fn is_enabled(&self) -> bool {
        self.sender.is_some()
    }

    /// Queue a lookup. With `overwrite`, fetched values replace existing ones;
    /// otherwise they only fill empty fields. No-op when metadata is disabled.
    pub async fn request(&self, pool: &SqlitePool, game_id: &str, overwrite: bool) -> Result<()> {
        let Some(sender) = &self.sender else {
            return Ok(());
        };
        library::set_metadata_status(pool, game_id, "pending", None).await?;
        if sender
            .send(Job {
                game_id: game_id.to_string(),
                overwrite,
            })
            .is_err()
        {
            tracing::error!("metadata worker has stopped");
        }
        Ok(())
    }
}

/// Start the worker (if enabled) and resume lookups left pending.
pub async fn start(
    pool: SqlitePool,
    config: Arc<Config>,
    stores: Stores,
    steamgriddb_key: artwork_key::SteamGridDbKey,
) -> Result<MetadataQueue> {
    if !config.metadata.enabled {
        return Ok(MetadataQueue::disabled());
    }
    let http = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|error| crate::error::Error::Internal(format!("http client: {error}")))?;

    let (sender, mut receiver) = mpsc::unbounded_channel::<Job>();
    let pending: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM games
             WHERE metadata_status = 'pending' AND deleted_at IS NULL",
    )
    .fetch_all(&pool)
    .await?;
    for game_id in pending {
        let _ = sender.send(Job {
            game_id,
            overwrite: false,
        });
    }

    let pipeline = provider::Pipeline::standard(steamgriddb_key);
    tokio::spawn(async move {
        while let Some(job) = receiver.recv().await {
            if let Err(error) = run(&http, &pipeline, &pool, &stores, &job).await {
                tracing::error!(game_id = %job.game_id, %error, "metadata job failed");
            }
            tokio::time::sleep(PAUSE_BETWEEN_JOBS).await;
        }
    });

    Ok(MetadataQueue {
        sender: Some(sender),
    })
}

async fn run(
    http: &reqwest::Client,
    pipeline: &provider::Pipeline,
    pool: &SqlitePool,
    stores: &Stores,
    job: &Job,
) -> Result<()> {
    let game = match library::get_game(pool, &job.game_id).await {
        Ok(game) if game.deleted_at.is_some() => return Ok(()),
        Ok(game) => game,
        Err(crate::error::Error::NotFound) => return Ok(()),
        Err(error) => return Err(error),
    };
    let target = target(pool, &game.id).await?;
    let ctx = provider::Context {
        http,
        game: &game,
        target: target.as_ref(),
    };
    match pipeline.fetch(&ctx).await {
        Ok(Some(fetched)) => {
            apply(pool, stores, &game, fetched, job.overwrite).await?;
            library::set_metadata_status(pool, &game.id, "done", None).await?;
            tracing::info!(game = %game.title, "metadata updated");
        }
        Ok(None) => {
            library::set_metadata_status(
                pool,
                &game.id,
                "not_found",
                Some(
                    "Nothing matched on PCGamingWiki, Steam or Wikipedia. Set a page on the game's admin page.",
                ),
            )
            .await?;
        }
        Err(error) => {
            tracing::warn!(game = %game.title, %error, "metadata lookup failed");
            library::set_metadata_status(pool, &game.id, "failed", Some(&error)).await?;
        }
    }
    Ok(())
}

/// What a game's current (else newest) version runs on, and its launch file.
pub struct Target {
    pub platform: library::Platform,
    pub launch: String,
}

async fn target(pool: &SqlitePool, game_id: &str) -> Result<Option<Target>> {
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT platform, launch_command FROM game_versions WHERE game_id = ?
         ORDER BY is_current DESC, created_at DESC LIMIT 1",
    )
    .bind(game_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(|(platform, launch)| {
        Some(Target {
            platform: library::Platform::parse(&platform)?,
            launch,
        })
    }))
}

/// A console's name as Wikipedia writes it (searches add it).
pub fn console_name(platform: &str) -> &'static str {
    match platform {
        "switch" => "Nintendo Switch",
        "gamecube" => "GameCube",
        "wii" => "Wii",
        "nes" => "Nintendo Entertainment System",
        "snes" => "Super Nintendo Entertainment System",
        "n64" => "Nintendo 64",
        "gb" => "Game Boy",
        "gbc" => "Game Boy Color",
        "gba" => "Game Boy Advance",
        "nds" => "Nintendo DS",
        "genesis" => "Sega Genesis",
        "ps1" => "PlayStation",
        "ps2" => "PlayStation 2",
        "psp" => "PlayStation Portable",
        _ => "PC",
    }
}

/// The ROM's file name without extension, from a launch command.
pub fn rom_stem(launch: &str) -> Option<String> {
    let file = launch.trim().trim_matches(['"', '\'']);
    let name = file.rsplit(['/', '\\']).next()?;
    let stem = match name.rfind('.') {
        Some(i) if i > 0 => &name[..i],
        _ => name,
    };
    (!stem.trim().is_empty()).then(|| stem.trim().to_string())
}

#[derive(Debug, Default)]
pub struct Fetched {
    /// Official title (the matched PCGamingWiki page).
    pub title: Option<String>,
    pub pcgamingwiki_page: Option<String>,
    pub wikipedia_page: Option<String>,
    pub steam_app_id: Option<i64>,
    pub description: Option<String>,
    pub developers: Option<String>,
    pub publishers: Option<String>,
    pub genres: Option<String>,
    pub release_date: Option<String>,
    pub save_locations: Vec<SaveLocation>,
    pub cover: Option<Vec<u8>>,
    pub banner: Option<Vec<u8>>,
}

/// Download an image, returning `None` (and logging) on any problem: missing
/// artwork shouldn't fail the whole lookup.
async fn download_image(http: &reqwest::Client, url: &str) -> Option<Vec<u8>> {
    let response = match http.get(url).send().await {
        Ok(response) if response.status().is_success() => response,
        Ok(response) => {
            tracing::debug!(%url, status = %response.status(), "image not available");
            return None;
        }
        Err(error) => {
            tracing::debug!(%url, %error, "image download failed");
            return None;
        }
    };
    if response
        .content_length()
        .is_some_and(|length| length > assets::MAX_IMAGE_BYTES as u64)
    {
        return None;
    }
    // Read piece by piece and give up past the limit, even if the server
    // didn't say how big the image is.
    let mut response = response;
    let mut bytes = Vec::new();
    while let Some(piece) = response.chunk().await.ok()? {
        if bytes.len() + piece.len() > assets::MAX_IMAGE_BYTES {
            tracing::debug!(%url, "image is too large");
            return None;
        }
        bytes.extend_from_slice(&piece);
    }
    assets::sniff_extension(&bytes).is_some().then_some(bytes)
}

fn pick(existing: &Option<String>, fetched: Option<String>, overwrite: bool) -> Option<String> {
    if overwrite {
        fetched.or_else(|| existing.clone())
    } else {
        existing.clone().or(fetched)
    }
}

/// Write fetched values. Without `overwrite`, only empty fields are filled,
/// so manual edits survive automatic lookups.
pub async fn apply(
    pool: &SqlitePool,
    stores: &Stores,
    game: &Game,
    fetched: Fetched,
    overwrite: bool,
) -> Result<()> {
    let save_locations_json = if !game.save_locations_custom
        && !fetched.save_locations.is_empty()
        && (overwrite || game.save_locations_json.is_none())
    {
        serde_json::to_string(&fetched.save_locations).ok()
    } else {
        game.save_locations_json.clone()
    };
    let steam_app_id = if overwrite {
        fetched.steam_app_id.or(game.steam_app_id)
    } else {
        game.steam_app_id.or(fetched.steam_app_id)
    };

    // Nobody chose the title (it came from the folder name), so adopt the
    // official one. The slug stays, keeping links stable.
    let title = match fetched.title {
        Some(official) if !game.title_is_custom && !official.trim().is_empty() => official,
        _ => game.title.clone(),
    };

    sqlx::query(
        "UPDATE games SET title = ?, description = ?, developers = ?, publishers = ?, genres = ?,
             release_date = ?, pcgamingwiki_page = ?, wikipedia_page = ?, steam_app_id = ?,
             save_locations_json = ?, updated_at = ?
         WHERE id = ?",
    )
    .bind(title)
    .bind(pick(&game.description, fetched.description, overwrite))
    .bind(pick(&game.developers, fetched.developers, overwrite))
    .bind(pick(&game.publishers, fetched.publishers, overwrite))
    .bind(pick(&game.genres, fetched.genres, overwrite))
    .bind(pick(&game.release_date, fetched.release_date, overwrite))
    .bind(pick(
        &game.pcgamingwiki_page,
        fetched.pcgamingwiki_page,
        overwrite,
    ))
    .bind(pick(
        &game.wikipedia_page,
        fetched.wikipedia_page,
        overwrite,
    ))
    .bind(steam_app_id)
    .bind(save_locations_json)
    .bind(now())
    .bind(&game.id)
    .execute(pool)
    .await?;

    for (kind, current, bytes) in [
        (ImageKind::Cover, &game.cover_image, fetched.cover),
        (ImageKind::Banner, &game.banner_image, fetched.banner),
    ] {
        let Some(bytes) = bytes else { continue };
        if !overwrite && current.is_some() {
            continue;
        }
        match assets::store_image(stores, &bytes).await {
            Ok(name) => library::set_game_image(pool, stores, &game.id, kind, Some(&name)).await?,
            Err(error) => tracing::warn!(game = %game.title, %error, "could not store artwork"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::pick;

    #[test]
    fn pick_respects_overwrite() {
        let existing = Some("manual".to_string());
        assert_eq!(
            pick(&existing, Some("fetched".into()), false).as_deref(),
            Some("manual")
        );
        assert_eq!(
            pick(&existing, Some("fetched".into()), true).as_deref(),
            Some("fetched")
        );
        assert_eq!(pick(&existing, None, true).as_deref(), Some("manual"));
        assert_eq!(
            pick(&None, Some("fetched".into()), false).as_deref(),
            Some("fetched")
        );
    }
}
