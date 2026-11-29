//! Automatic game metadata: descriptions, artwork and save locations.
//!
//! Sources (both free, no API keys):
//! * PCGamingWiki: finds the game, developers/genres/release date, the Steam
//!   app id, a cover fallback, and save-game locations.
//! * Steam store: description and artwork, when a Steam app id is known.
//!
//! Lookups run on a background queue, one game at a time, with a pause
//! between jobs to be polite to both services.

pub mod pcgw;
pub mod steam;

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
pub async fn start(pool: SqlitePool, config: Arc<Config>, stores: Stores) -> Result<MetadataQueue> {
    if !config.metadata.enabled {
        return Ok(MetadataQueue::disabled());
    }
    let http = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|error| crate::error::Error::Internal(format!("http client: {error}")))?;

    let (sender, mut receiver) = mpsc::unbounded_channel::<Job>();
    let pending: Vec<String> =
        sqlx::query_scalar("SELECT id FROM games WHERE metadata_status = 'pending'")
            .fetch_all(&pool)
            .await?;
    for game_id in pending {
        let _ = sender.send(Job {
            game_id,
            overwrite: false,
        });
    }

    tokio::spawn(async move {
        while let Some(job) = receiver.recv().await {
            if let Err(error) = run(&http, &pool, &stores, &job).await {
                tracing::error!(game_id = %job.game_id, %error, "metadata job failed");
            }
            tokio::time::sleep(PAUSE_BETWEEN_JOBS).await;
        }
    });

    Ok(MetadataQueue {
        sender: Some(sender),
    })
}

async fn run(http: &reqwest::Client, pool: &SqlitePool, stores: &Stores, job: &Job) -> Result<()> {
    let game = match library::get_game(pool, &job.game_id).await {
        Ok(game) => game,
        Err(crate::error::Error::NotFound) => return Ok(()),
        Err(error) => return Err(error),
    };
    match fetch(http, &game).await {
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
                    "No matching PCGamingWiki page or Steam app. Set one on the game's admin page.",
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

#[derive(Debug, Default)]
pub struct Fetched {
    /// Official title (the matched PCGamingWiki page).
    pub title: Option<String>,
    pub pcgamingwiki_page: Option<String>,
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

/// Look the game up. `Ok(None)` means nothing matched.
async fn fetch(http: &reqwest::Client, game: &Game) -> Result<Option<Fetched>, String> {
    let query = game.pcgamingwiki_page.as_deref().unwrap_or(&game.title);
    let page = pcgw::find_page(http, query).await?;

    let mut fetched = Fetched::default();
    let mut wiki_cover = None;
    if let Some(page) = &page {
        let infobox = pcgw::parse_infobox(&page.wikitext);
        fetched.title = Some(page.title.clone());
        fetched.pcgamingwiki_page = Some(page.title.clone());
        fetched.developers = infobox.developers;
        fetched.publishers = infobox.publishers;
        fetched.genres = infobox.genres;
        fetched.release_date = infobox.release_date;
        fetched.steam_app_id = infobox.steam_app_id;
        fetched.save_locations = pcgw::parse_save_locations(&page.wikitext);
        wiki_cover = infobox.cover_file;
    }

    // An admin-set Steam id wins over the wiki's.
    let steam_app_id = game.steam_app_id.or(fetched.steam_app_id);
    fetched.steam_app_id = steam_app_id;
    let mut found_on_steam = false;
    if let Some(app_id) = steam_app_id {
        if let Some(details) = steam::app_details(http, app_id).await? {
            found_on_steam = true;
            fetched.description = details.description;
            fetched.developers = details.developers.or(fetched.developers);
            fetched.publishers = details.publishers.or(fetched.publishers);
            fetched.genres = details.genres.or(fetched.genres);
            fetched.release_date = details.release_date.or(fetched.release_date);
        }
        fetched.cover = download_image(http, &steam::cover_url(app_id)).await;
        fetched.banner = match download_image(http, &steam::banner_url(app_id)).await {
            Some(bytes) => Some(bytes),
            None => download_image(http, &steam::header_url(app_id)).await,
        };
    }

    if fetched.cover.is_none() {
        if let Some(file) = wiki_cover {
            if let Some(url) = pcgw::image_url(http, &file, COVER_WIDTH).await? {
                fetched.cover = download_image(http, &url).await;
            }
        }
    }

    if page.is_none() && !found_on_steam {
        return Ok(None);
    }
    Ok(Some(fetched))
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
             release_date = ?, pcgamingwiki_page = ?, steam_app_id = ?, save_locations_json = ?,
             updated_at = ?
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
