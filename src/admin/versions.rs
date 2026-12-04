//! A game's versions: importing, editing, making current, re-indexing,
//! storage and removal.

use rocket::form::Form;
use rocket::{post, FromForm, State};

use super::game_url;
use crate::auth::AdminUser;
use crate::error::Error;
use crate::library::{self, scan, Channel, NewVersion, Platform};
use crate::state::AppState;
use crate::web::{flash_error, flash_success, FormResult};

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
    let back = game_url(id, "versions");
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
    let back = game_url(&version.game_id, "versions");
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
    let back = game_url(&version.game_id, "versions");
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
    let back = game_url(&version.game_id, "versions");
    let dir = library::version_dir(&state.config, &game, &version.name)?;
    if !scan::is_real_dir(&dir).await {
        return flash_error(
            back,
            Error::bad_request(
                "This version has no folder to re-index: its files are only in storage.",
            ),
        );
    }
    library::request_reindex(&state.pool, id).await?;
    state.manifests.enqueue(id);
    flash_success(
        game_url(&version.game_id, "versions"),
        format!(
            "Re-indexing \"{}\"… players can keep downloading it meanwhile.",
            version.name
        ),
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
    let back = game_url(&version.game_id, "versions");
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
        game_url(&version.game_id, "versions"),
        format!("Copying \"{}\" into storage again…", version.name),
    )
}

#[post("/admin/versions/<id>/delete")]
pub async fn delete_version(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    let version = library::get_version(&state.pool, id).await?;
    library::delete_version(&state.pool, id).await?;
    flash_success(
        game_url(&version.game_id, "versions"),
        format!(
            "Removed \"{}\" from Ferric. Its files are untouched, and auto-import \
             will skip the folder until you import it by hand.",
            version.name
        ),
    )
}
