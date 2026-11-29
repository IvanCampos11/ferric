//! Admin pages: library import, game/version management, users and invites.

use rocket::form::Form;
use rocket::fs::TempFile;
use rocket::request::FlashMessage;
use rocket::{get, post, routes, uri, FromForm, Route, State};
use rocket_dyn_templates::{context, Template};
use tokio::io::AsyncReadExt;

use crate::assets;
use crate::auth::{self, AdminUser};
use crate::error::{Error, Result};
use crate::library::{self, scan, Channel, GameDetails, ImageKind, NewVersion, Platform};
use crate::state::AppState;
use crate::web::{flash_error, flash_success, flash_view, FormResult};

pub fn routes() -> Vec<Route> {
    routes![
        dashboard,
        scan_now,
        import_game,
        game_page,
        update_game,
        fetch_metadata,
        upload_images,
        remove_image,
        archive_game,
        unarchive_game,
        delete_game,
        cancel_upload,
        update_save_locations,
        import_version,
        update_version,
        make_current,
        rescan_version,
        free_version_folder,
        retry_copy,
        delete_version,
        create_invite,
        delete_invite,
        disable_user,
        enable_user,
        promote_user,
        demote_user,
    ]
}

#[get("/admin")]
pub async fn dashboard(
    state: &State<AppState>,
    admin: AdminUser,
    flash: Option<FlashMessage<'_>>,
) -> Result<Template> {
    let libraries = scan::scan_libraries(&state.pool, &state.config).await?;
    let play_stats = library::play_stats_by_game(&state.pool).await?;
    let games: Vec<AdminGameRow> = library::list_games(&state.pool, true)
        .await?
        .into_iter()
        .map(|item| AdminGameRow {
            stats: play_stats.get(&item.game.id).cloned().unwrap_or_default(),
            item,
        })
        .collect();
    let users = auth::list_users(&state.pool).await?;
    let invites = auth::list_invites(&state.pool).await?;
    let uploads = crate::uploads::list(&state.pool).await?;
    let last_scan = state
        .last_scan
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    Ok(Template::render(
        "admin/index",
        context! {
            title: "Admin",
            user: &admin.0,
            libraries,
            games,
            users,
            invites,
            uploads,
            scan_summary: last_scan.as_ref().map(|report| report.summary()),
            last_scan,
            auto_scan: state.config.scan.auto_import && state.config.scan.interval_minutes > 0,
            scan_interval: state.config.scan.interval_minutes,
            invite_ttl_days: state.config.auth.invite_ttl_days,
            flash: flash_view(flash),
        },
    ))
}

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

#[post("/admin/scan")]
pub async fn scan_now(state: &State<AppState>, _admin: AdminUser) -> FormResult {
    let report = scan::run(state).await?;
    flash_success("/admin", format!("Scan finished. {}", report.summary()))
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
        Err(error) => return flash_error("/admin", error),
    };
    state.metadata.request(&state.pool, &game.id, false).await?;
    flash_success(
        uri!(game_page(id = &game.id)).to_string(),
        format!(
            "Imported \"{}\". Now import at least one version.",
            game.title
        ),
    )
}

#[get("/admin/games/<id>")]
pub async fn game_page(
    state: &State<AppState>,
    admin: AdminUser,
    id: &str,
    flash: Option<FlashMessage<'_>>,
) -> Result<Template> {
    let game = library::get_game(&state.pool, id).await?;
    let library_storage = state
        .config
        .library(&game.library_id)
        .and_then(|library| library.storage.clone());
    let mut versions = Vec::new();
    for version in library::list_versions(&state.pool, id).await? {
        let has_folder = match library::version_dir(&state.config, &game, &version.name) {
            Ok(dir) => scan::is_real_dir(&dir).await,
            Err(_) => false,
        };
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
    Ok(Template::render(
        "admin/game",
        context! {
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
            unimported,
            scan_error,
            platforms,
            channels,
            metadata_enabled: state.metadata.is_enabled(),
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
    let back = uri!(game_page(id = id)).to_string();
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
    steam_app_id: Option<String>,
}

/// Save lookup hints and re-fetch, replacing existing metadata and artwork.
#[post("/admin/games/<id>/metadata", data = "<form>")]
pub async fn fetch_metadata(
    state: &State<AppState>,
    _admin: AdminUser,
    id: &str,
    form: Form<MetadataForm>,
) -> FormResult {
    let back = uri!(game_page(id = id)).to_string();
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
        steam_app_id,
    )
    .await
    {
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
    let back = uri!(game_page(id = id)).to_string();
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
    flash_success(uri!(game_page(id = id)).to_string(), "Image removed.")
}

#[post("/admin/games/<id>/archive")]
pub async fn archive_game(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    library::set_game_archived(&state.pool, id, true).await?;
    flash_success(
        uri!(game_page(id = id)).to_string(),
        "Archived. Players can no longer see it.",
    )
}

#[post("/admin/games/<id>/unarchive")]
pub async fn unarchive_game(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    library::set_game_archived(&state.pool, id, false).await?;
    flash_success(uri!(game_page(id = id)).to_string(), "Restored.")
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
    let back = uri!(game_page(id = id)).to_string();
    if form.confirm.trim() != game.slug {
        return flash_error(
            back,
            Error::bad_request(format!(
                "Type \"{}\" to confirm deleting this game.",
                game.slug
            )),
        );
    }
    if let Err(error) = library::delete_game(
        &state.pool,
        &state.config,
        &state.stores,
        id,
        form.delete_files,
    )
    .await
    {
        // The game may already be gone (files failed to delete): go home.
        return flash_error("/admin", error);
    }
    let files = if form.delete_files {
        "Its folder was deleted from the library."
    } else {
        "Its folder was left on disk and won't be re-imported automatically."
    };
    flash_success("/admin", format!("Deleted \"{}\". {files}", game.title))
}

#[post("/admin/uploads/<id>/cancel")]
pub async fn cancel_upload(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    let upload = crate::uploads::get(&state.pool, id).await?;
    crate::uploads::delete_upload(&state.pool, &upload).await?;
    flash_success(
        "/admin",
        format!(
            "Cancelled the upload of {}/{}.",
            upload.game_folder, upload.version_name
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
    let back = uri!(game_page(id = id)).to_string();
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

// ------------------------------------------------------------- versions

#[derive(FromForm)]
pub struct VersionForm {
    name: String,
    platform: Platform,
    channel: Option<Channel>,
    launch_command: String,
    setup_command: Option<String>,
    make_current: bool,
}

#[post("/admin/games/<id>/versions", data = "<form>")]
pub async fn import_version(
    state: &State<AppState>,
    _admin: AdminUser,
    id: &str,
    form: Form<VersionForm>,
) -> FormResult {
    let back = uri!(game_page(id = id)).to_string();
    let game = library::get_game(&state.pool, id).await?;
    let input = NewVersion {
        name: &form.name,
        platform: form.platform,
        channel: form.channel.unwrap_or_default(),
        launch_command: &form.launch_command,
        setup_command: form.setup_command.as_deref(),
        make_current: form.make_current,
    };
    match library::import_version(&state.pool, &state.config, &game, input).await {
        Ok(version) => {
            state.manifests.enqueue(&version.id);
            flash_success(
                back,
                format!("Version \"{}\" imported; indexing files…", version.name),
            )
        }
        Err(error) => flash_error(back, error),
    }
}

#[derive(FromForm)]
pub struct EditVersionForm {
    channel: Option<Channel>,
    launch_command: String,
    setup_command: Option<String>,
}

#[post("/admin/versions/<id>", data = "<form>")]
pub async fn update_version(
    state: &State<AppState>,
    _admin: AdminUser,
    id: &str,
    form: Form<EditVersionForm>,
) -> FormResult {
    let version = library::get_version(&state.pool, id).await?;
    let back = uri!(game_page(id = &version.game_id)).to_string();
    match library::update_version(
        &state.pool,
        id,
        form.channel.unwrap_or_default(),
        &form.launch_command,
        form.setup_command.as_deref(),
    )
    .await
    {
        Ok(()) => flash_success(back, format!("Saved \"{}\".", version.name)),
        Err(error) => flash_error(back, error),
    }
}

#[post("/admin/versions/<id>/current")]
pub async fn make_current(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    let version = library::get_version(&state.pool, id).await?;
    let back = uri!(game_page(id = &version.game_id)).to_string();
    match library::set_current_version(&state.pool, id).await {
        Ok(()) => flash_success(
            back,
            format!(
                "\"{}\" is now the current {} {} version. Clients will update to it.",
                version.name, version.platform, version.channel
            ),
        ),
        Err(error) => flash_error(back, error),
    }
}

#[post("/admin/versions/<id>/rescan")]
pub async fn rescan_version(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    let version = library::get_version(&state.pool, id).await?;
    let game = library::get_game(&state.pool, &version.game_id).await?;
    let back = uri!(game_page(id = &version.game_id)).to_string();
    let dir = library::version_dir(&state.config, &game, &version.name)?;
    if !scan::is_real_dir(&dir).await {
        return flash_error(
            back,
            Error::bad_request(
                "This version has no folder to re-index: its files are only in storage.",
            ),
        );
    }
    library::mark_manifest_pending(&state.pool, id).await?;
    state.manifests.enqueue(id);
    flash_success(
        uri!(game_page(id = &version.game_id)).to_string(),
        format!("Re-indexing \"{}\"…", version.name),
    )
}

/// Delete a version's folder once its files are safely in a store.
#[post("/admin/versions/<id>/free")]
pub async fn free_version_folder(
    state: &State<AppState>,
    _admin: AdminUser,
    id: &str,
) -> FormResult {
    let version = library::get_version(&state.pool, id).await?;
    let back = uri!(game_page(id = &version.game_id)).to_string();
    let Some(store) = &version.content_store else {
        return flash_error(
            back,
            Error::bad_request("This version is served from its folder; it can't be removed."),
        );
    };
    let game = library::get_game(&state.pool, &version.game_id).await?;
    let dir = library::version_dir(&state.config, &game, &version.name)?;
    if scan::is_real_dir(&dir).await {
        tokio::fs::remove_dir_all(&dir).await?;
    }
    flash_success(
        back,
        format!(
            "Deleted the folder of \"{}\". Players keep downloading it from storage {store}.",
            version.name
        ),
    )
}

#[post("/admin/versions/<id>/copy")]
pub async fn retry_copy(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    let version = library::get_version(&state.pool, id).await?;
    sqlx::query("UPDATE game_versions SET content_error = NULL WHERE id = ?")
        .bind(id)
        .execute(&state.pool)
        .await?;
    state.manifests.enqueue_ingest(id);
    flash_success(
        uri!(game_page(id = &version.game_id)).to_string(),
        format!("Copying \"{}\" into storage again…", version.name),
    )
}

#[post("/admin/versions/<id>/delete")]
pub async fn delete_version(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    let version = library::get_version(&state.pool, id).await?;
    library::delete_version(&state.pool, id).await?;
    flash_success(
        uri!(game_page(id = &version.game_id)).to_string(),
        format!(
            "Removed \"{}\" from Ferric. Its files are untouched, and auto-import \
             will skip the folder until you import it by hand.",
            version.name
        ),
    )
}

// ------------------------------------------------------ users & invites

#[derive(FromForm)]
pub struct InviteForm {
    is_admin: bool,
}

#[post("/admin/invites", data = "<form>")]
pub async fn create_invite(
    state: &State<AppState>,
    admin: AdminUser,
    form: Form<InviteForm>,
) -> FormResult {
    let token = auth::create_invite(
        &state.pool,
        Some(&admin.id),
        form.is_admin,
        state.config.auth.invite_ttl_days,
    )
    .await?;
    let url = auth::invite_url(&state.config.server.public_url, &token);
    flash_success("/admin", format!("Invite link (shown once): {url}"))
}

#[post("/admin/invites/<id>/delete")]
pub async fn delete_invite(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    auth::delete_invite(&state.pool, id).await?;
    flash_success("/admin", "Invite deleted.")
}

fn not_yourself(admin: &AdminUser, id: &str, action: &str) -> Result<()> {
    if id == admin.id {
        Err(Error::bad_request(format!("You can't {action} yourself.")))
    } else {
        Ok(())
    }
}

#[post("/admin/users/<id>/disable")]
pub async fn disable_user(state: &State<AppState>, admin: AdminUser, id: &str) -> FormResult {
    if let Err(error) = not_yourself(&admin, id, "disable") {
        return flash_error("/admin", error);
    }
    auth::set_disabled(&state.pool, id, true).await?;
    flash_success("/admin", "User disabled and signed out everywhere.")
}

#[post("/admin/users/<id>/enable")]
pub async fn enable_user(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    auth::set_disabled(&state.pool, id, false).await?;
    flash_success("/admin", "User enabled.")
}

#[post("/admin/users/<id>/promote")]
pub async fn promote_user(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    auth::set_admin(&state.pool, id, true).await?;
    flash_success("/admin", "User is now an admin.")
}

/// Admins can't demote themselves, so at least one admin always remains.
#[post("/admin/users/<id>/demote")]
pub async fn demote_user(state: &State<AppState>, admin: AdminUser, id: &str) -> FormResult {
    if let Err(error) = not_yourself(&admin, id, "demote") {
        return flash_error("/admin", error);
    }
    auth::set_admin(&state.pool, id, false).await?;
    flash_success("/admin", "User is no longer an admin.")
}
