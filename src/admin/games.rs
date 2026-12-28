//! Games: the list, one game's page (with its tabs) and its settings.

use rocket::form::Form;
use rocket::fs::TempFile;
use rocket::request::FlashMessage;
use rocket::{get, post, FromForm, State};
use rocket_dyn_templates::{context, Template};
use tokio::io::AsyncReadExt;

use super::game_url;
use crate::assets;
use crate::auth::AdminUser;
use crate::error::{Error, Result};
use crate::library::{self, scan, Channel, GameDetails, ImageKind, Platform};
use crate::state::AppState;
use crate::web::{flash_error, flash_success, flash_view, FormResult};

#[derive(serde::Serialize)]
struct AdminVersionRow {
    #[serde(flatten)]
    version: library::Version,
    /// Where the files are served from, in words.
    files: String,
    has_folder: bool,
    /// Files are in a store and also still in the folder.
    can_free: bool,
    can_retry_copy: bool,
}

#[derive(serde::Serialize)]
struct AdminGameRow {
    #[serde(flatten)]
    item: library::GameListItem,
    stats: library::GamePlayStats,
}

// ---------------------------------------------------------------- games

#[derive(FromForm)]
pub struct ImportGameForm {
    library_id: String,
    folder: String,
    title: String,
}

#[post("/admin/games/import", data = "<form>")]
pub async fn import_game(
    state: &State<AppState>,
    _admin: AdminUser,
    form: Form<ImportGameForm>,
) -> FormResult {
    let game = match library::import_game(
        &state.pool,
        &state.config,
        &form.library_id,
        &form.folder,
        Some(&form.title),
    )
    .await
    {
        Ok(game) => game,
        Err(error) => return flash_error("/admin/libraries", error),
    };
    state.metadata.request(&state.pool, &game.id, false).await?;
    state.notify.game_added(&game.title);
    flash_success(
        game_url(&game.id, "versions"),
        format!(
            "Imported \"{}\". Now import at least one version.",
            game.title
        ),
    )
}

/// The game page's tabs, in order.
pub const TABS: [(&str, &str); 6] = [
    ("versions", "Versions"),
    ("details", "Details"),
    ("artwork", "Artwork"),
    ("saves", "Save locations"),
    ("players", "Players"),
    ("settings", "Settings"),
];

#[derive(serde::Serialize)]
struct GameListRow {
    #[serde(flatten)]
    row: AdminGameRow,
    cover_url: Option<String>,
    versions: i64,
}

/// All games, with search and a filter.
#[get("/admin/games?<q>&<show>")]
pub async fn games_page(
    state: &State<AppState>,
    admin: AdminUser,
    q: Option<&str>,
    show: Option<&str>,
    flash: Option<FlashMessage<'_>>,
) -> Result<Template> {
    let query = q.map(str::trim).unwrap_or_default().to_lowercase();
    let show = match show {
        Some("archived") => "archived",
        Some("all") => "all",
        Some("attention") => "attention",
        _ => "active",
    };
    let play_stats = library::play_stats_by_game(&state.pool).await?;
    let version_counts: std::collections::HashMap<String, i64> =
        sqlx::query_as::<_, (String, i64)>(
            "SELECT game_id, COUNT(*) FROM game_versions GROUP BY game_id",
        )
        .fetch_all(&state.pool)
        .await?
        .into_iter()
        .collect();
    let all = library::list_games(&state.pool, true).await?;
    let counts = (
        all.iter()
            .filter(|item| item.game.archived_at.is_none())
            .count(),
        all.iter()
            .filter(|item| item.game.archived_at.is_some())
            .count(),
        all.len(),
    );
    let games: Vec<GameListRow> = all
        .into_iter()
        .filter(|item| match show {
            "archived" => item.game.archived_at.is_some(),
            "all" => true,
            "attention" => item.platforms.is_none() || item.game.metadata_status == "failed",
            _ => item.game.archived_at.is_none(),
        })
        .filter(|item| {
            query.is_empty()
                || item.game.title.to_lowercase().contains(&query)
                || item.game.folder.to_lowercase().contains(&query)
        })
        .map(|item| GameListRow {
            cover_url: item.game.cover_image.as_deref().map(assets::url),
            versions: version_counts.get(&item.game.id).copied().unwrap_or(0),
            row: AdminGameRow {
                stats: play_stats.get(&item.game.id).cloned().unwrap_or_default(),
                item,
            },
        })
        .collect();
    Ok(Template::render(
        "admin/games",
        context! {
            title: "Games",
            section: "games",
            user: &admin.0,
            games,
            q: query,
            show,
            active_count: counts.0,
            archived_count: counts.1,
            total_count: counts.2,
            flash: flash_view(flash),
        },
    ))
}

#[get("/admin/games/<id>?<tab>", rank = 2)]
pub async fn game_page(
    state: &State<AppState>,
    admin: AdminUser,
    id: &str,
    tab: Option<&str>,
    flash: Option<FlashMessage<'_>>,
) -> Result<Template> {
    let tab = TABS
        .iter()
        .map(|(key, _)| *key)
        .find(|key| Some(*key) == tab)
        .unwrap_or("versions");
    let game = library::get_game(&state.pool, id).await?;
    if game.deleted_at.is_some() {
        // In the trash: restore it from there first.
        return Err(Error::NotFound);
    }
    let library_storage = state.stores.library_storage(&game.library_id);
    let mut versions = Vec::new();
    for version in library::list_versions(&state.pool, id).await? {
        let has_folder = library::loose::files_on_disk(&state.config, &game, &version).await;
        let files = match (
            &version.content_store,
            &version.content_error,
            &library_storage,
        ) {
            (Some(store), _, _) => format!("in storage {store}"),
            (None, Some(_), Some(store)) => format!("copy to {store} failed"),
            (None, None, Some(store)) if version.is_ready() => format!("copying to {store}…"),
            _ => "in its folder".to_string(),
        };
        versions.push(AdminVersionRow {
            can_free: version.content_store.is_some() && has_folder,
            can_retry_copy: version.content_store.is_none()
                && version.content_error.is_some()
                && library_storage.is_some(),
            has_folder,
            files,
            version,
        });
    }
    let (unimported, scan_error) =
        match scan::unimported_versions(&state.pool, &state.config, &game).await {
            Ok(folders) => (folders, None),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };
    let platforms: Vec<&str> = Platform::ALL.iter().map(|p| p.as_str()).collect();
    let channels: Vec<&str> = Channel::ALL.iter().map(|c| c.as_str()).collect();
    let players = library::players_of_game(&state.pool, id).await?;
    let play_stats = library::play_stats_by_game(&state.pool)
        .await?
        .remove(id)
        .unwrap_or_default();
    let save_locations_text: String = game
        .save_locations()
        .iter()
        .map(|location| format!("{}: {}\n", location.platform, location.path))
        .collect();
    let ready_versions = versions.iter().filter(|row| row.version.is_ready()).count();
    let default_keep = library::cleanup::default_keep(&state.pool).await?;
    let cleanup = library::cleanup::plan_for_game(&state.pool, &game, default_keep).await?;
    let library_label = match &library_storage {
        Some(store) => format!("{} · storage {store}", game.library_id),
        None => game.library_id.clone(),
    };
    let (save_count, save_players) =
        library::trash::game_save_counts(&state.pool, &game.id).await?;
    Ok(Template::render(
        "admin/game",
        context! {
            section: "games",
            tab,
            tabs: TABS,
            ready_versions,
            library_label,
            players,
            play_stats,
            save_locations_text,
            title: &game.title,
            user: &admin.0,
            save_locations: game.save_locations(),
            cover_url: game.cover_image.as_deref().map(assets::url),
            banner_url: game.banner_image.as_deref().map(assets::url),
            game: &game,
            versions,
            default_keep,
            cleanup,
            unimported,
            scan_error,
            platforms,
            channels,
            metadata_enabled: state.metadata.is_enabled(),
            save_count,
            save_players,
            trash_days: state.config.trash.keep_days,
            flash: flash_view(flash),
        },
    ))
}

#[derive(FromForm)]
pub struct GameForm {
    title: String,
    slug: String,
    description: Option<String>,
    developers: Option<String>,
    publishers: Option<String>,
    genres: Option<String>,
    release_date: Option<String>,
}

#[post("/admin/games/<id>", data = "<form>")]
pub async fn update_game(
    state: &State<AppState>,
    _admin: AdminUser,
    id: &str,
    form: Form<GameForm>,
) -> FormResult {
    let back = game_url(id, "details");
    let details = GameDetails {
        title: &form.title,
        slug: &form.slug,
        description: form.description.as_deref(),
        developers: form.developers.as_deref(),
        publishers: form.publishers.as_deref(),
        genres: form.genres.as_deref(),
        release_date: form.release_date.as_deref(),
    };
    match library::update_game(&state.pool, id, &details).await {
        Ok(()) => flash_success(back, "Saved."),
        Err(error) => flash_error(back, error),
    }
}

#[derive(FromForm)]
pub struct MetadataForm {
    pcgamingwiki_page: Option<String>,
    wikipedia_page: Option<String>,
    steam_app_id: Option<String>,
    title_id: Option<String>,
}

/// Save lookup hints and re-fetch, replacing existing metadata and artwork.
#[post("/admin/games/<id>/metadata", data = "<form>")]
pub async fn fetch_metadata(
    state: &State<AppState>,
    _admin: AdminUser,
    id: &str,
    form: Form<MetadataForm>,
) -> FormResult {
    let back = game_url(id, "details");
    let steam_app_id = match form.steam_app_id.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(value) => match value.parse::<i64>() {
            Ok(app_id) => Some(app_id),
            Err(_) => {
                return flash_error(back, Error::bad_request("Steam app ID must be a number"))
            }
        },
    };
    if let Err(error) = library::set_metadata_hints(
        &state.pool,
        id,
        form.pcgamingwiki_page.as_deref(),
        form.wikipedia_page.as_deref(),
        steam_app_id,
    )
    .await
    {
        return flash_error(back, error);
    }
    if let Err(error) = library::set_title_id(&state.pool, id, form.title_id.as_deref()).await {
        return flash_error(back, error);
    }
    if !state.metadata.is_enabled() {
        return flash_success(
            back,
            "Saved. Automatic metadata is turned off ([metadata] enabled = false).",
        );
    }
    state.metadata.request(&state.pool, id, true).await?;
    flash_success(back, "Fetching metadata… reload in a few seconds.")
}

#[derive(FromForm)]
pub struct ImageForm<'r> {
    cover: Option<TempFile<'r>>,
    banner: Option<TempFile<'r>>,
}

async fn read_upload(file: &TempFile<'_>) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.open()
        .await?
        .take(assets::MAX_IMAGE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .await?;
    Ok(bytes)
}

#[post("/admin/games/<id>/images", data = "<form>")]
pub async fn upload_images(
    state: &State<AppState>,
    _admin: AdminUser,
    id: &str,
    form: Form<ImageForm<'_>>,
) -> FormResult {
    let back = game_url(id, "artwork");
    let mut changed = 0;
    for (kind, file) in [
        (ImageKind::Cover, &form.cover),
        (ImageKind::Banner, &form.banner),
    ] {
        // Browsers send an empty part for an untouched file input.
        let Some(file) = file.as_ref().filter(|file| file.len() > 0) else {
            continue;
        };
        let bytes = read_upload(file).await?;
        let name = match assets::store_image(&state.stores, &bytes).await {
            Ok(name) => name,
            Err(error) => return flash_error(back, error),
        };
        library::set_game_image(&state.pool, &state.stores, id, kind, Some(&name)).await?;
        changed += 1;
    }
    if changed == 0 {
        return flash_error(back, Error::bad_request("Choose an image to upload."));
    }
    flash_success(back, "Artwork updated.")
}

#[post("/admin/games/<id>/images/<kind>/remove")]
pub async fn remove_image(
    state: &State<AppState>,
    _admin: AdminUser,
    id: &str,
    kind: &str,
) -> FormResult {
    let kind = ImageKind::parse(kind).ok_or(Error::NotFound)?;
    library::set_game_image(&state.pool, &state.stores, id, kind, None).await?;
    flash_success(game_url(id, "artwork"), "Image removed.")
}

#[post("/admin/games/<id>/archive")]
pub async fn archive_game(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    library::set_game_archived(&state.pool, id, true).await?;
    flash_success(
        game_url(id, "settings"),
        "Archived. Players can no longer see it.",
    )
}

#[post("/admin/games/<id>/unarchive")]
pub async fn unarchive_game(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    library::set_game_archived(&state.pool, id, false).await?;
    flash_success(game_url(id, "settings"), "Restored.")
}

#[derive(FromForm)]
pub struct DeleteGameForm {
    /// Must equal the game's slug, so a stray click can't delete anything.
    confirm: String,
    delete_files: bool,
}

#[post("/admin/games/<id>/delete", data = "<form>")]
pub async fn delete_game(
    state: &State<AppState>,
    _admin: AdminUser,
    id: &str,
    form: Form<DeleteGameForm>,
) -> FormResult {
    let game = library::get_game(&state.pool, id).await?;
    let back = game_url(id, "settings");
    if form.confirm.trim() != game.slug {
        return flash_error(
            back,
            Error::bad_request(format!(
                "Type \"{}\" to confirm deleting this game.",
                game.slug
            )),
        );
    }
    if let Err(error) =
        library::trash::trash_game(&state.pool, &state.config, id, form.delete_files).await
    {
        return flash_error(back, error);
    }
    let files = if form.delete_files {
        "Its folder was moved to the library's trash folder."
    } else {
        "Its folder was left where it is."
    };
    flash_success(
        "/admin/games",
        format!(
            "\"{}\" is in the trash. {files} Restore it under Admin > Trash within {} days.",
            game.title, state.config.trash.keep_days
        ),
    )
}

#[derive(FromForm)]
pub struct SaveLocationsForm {
    locations: String,
}

#[post("/admin/games/<id>/saves", data = "<form>")]
pub async fn update_save_locations(
    state: &State<AppState>,
    _admin: AdminUser,
    id: &str,
    form: Form<SaveLocationsForm>,
) -> FormResult {
    let back = game_url(id, "saves");
    let locations = match library::parse_save_locations(&form.locations) {
        Ok(locations) => locations,
        Err(error) => return flash_error(back, error),
    };
    library::set_save_locations(&state.pool, id, &locations).await?;
    flash_success(
        back,
        if locations.is_empty() {
            "Save locations cleared. The next metadata fetch can fill them in."
        } else {
            "Save locations saved. Metadata lookups won't change them."
        },
    )
}
