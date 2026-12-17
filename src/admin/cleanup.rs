//! Old versions: deleting one (with a confirmation page showing what it
//! frees) and the "keep the newest N versions" settings.

use rocket::form::Form;
use rocket::request::FlashMessage;
use rocket::{get, post, FromForm, State};
use rocket_dyn_templates::{context, Template};

use super::game_url;
use crate::auth::AdminUser;
use crate::error::Result;
use crate::library::{self, cleanup, scan};
use crate::state::AppState;
use crate::web::{flash_error, flash_success, flash_view, FormResult};

/// Confirmation page for deleting a version.
#[get("/admin/versions/<id>/delete")]
pub async fn confirm_delete(
    state: &State<AppState>,
    admin: AdminUser,
    id: &str,
    flash: Option<FlashMessage<'_>>,
) -> Result<Template> {
    let version = library::get_version(&state.pool, id).await?;
    let game = library::get_game(&state.pool, &version.game_id).await?;
    let freed_bytes = cleanup::freed_bytes(&state.pool, std::slice::from_ref(&version.id)).await?;
    let has_folder = match library::version_dir(&state.config, &game, &version.name) {
        Ok(dir) => scan::is_real_dir(&dir).await,
        Err(_) => false,
    };
    // Another version of the same platform and channel that would take over.
    let successor: Option<String> = sqlx::query_scalar(
        "SELECT name FROM game_versions
         WHERE game_id = ? AND platform = ? AND channel = ? AND id != ?
           AND manifest_status = 'ready'
         ORDER BY created_at DESC, name DESC LIMIT 1",
    )
    .bind(&game.id)
    .bind(&version.platform)
    .bind(&version.channel)
    .bind(&version.id)
    .fetch_optional(&state.pool)
    .await?;
    Ok(Template::render(
        "admin/version_delete",
        context! {
            section: "games",
            title: format!("Delete {} {}", game.title, version.name),
            user: &admin.0,
            game: &game,
            version: &version,
            freed_bytes,
            has_folder,
            successor,
            flash: flash_view(flash),
        },
    ))
}

#[derive(FromForm)]
pub struct DeleteVersionForm {
    /// Also delete the version's folder from the library.
    delete_folder: bool,
}

#[post("/admin/versions/<id>/delete", data = "<form>")]
pub async fn delete_version(
    state: &State<AppState>,
    _admin: AdminUser,
    id: &str,
    form: Form<DeleteVersionForm>,
) -> FormResult {
    let version = library::get_version(&state.pool, id).await?;
    let back = game_url(&version.game_id, "versions");
    if let Err(error) =
        cleanup::remove_version(&state.pool, &state.config, &version, form.delete_folder).await
    {
        return flash_error(back, error);
    }
    let files = if form.delete_folder {
        "Its folder was deleted too."
    } else {
        "Its folder (if any) is untouched, and auto-import skips it until you import it by hand."
    };
    flash_success(
        back,
        format!(
            "Removed \"{}\" from Ferric. {files} Storage it alone used is freed by the daily cleanup.",
            version.name
        ),
    )
}

#[derive(FromForm)]
pub struct KeepForm {
    keep: String,
}

/// A game's own "keep the newest N" (empty: the server default).
#[post("/admin/games/<id>/keep-versions", data = "<form>")]
pub async fn set_game_keep(
    state: &State<AppState>,
    _admin: AdminUser,
    id: &str,
    form: Form<KeepForm>,
) -> FormResult {
    let back = game_url(id, "versions");
    let keep = match cleanup::parse_keep(&form.keep) {
        Ok(keep) => keep,
        Err(error) => return flash_error(back, error),
    };
    cleanup::set_game_keep(&state.pool, id, keep).await?;
    let message = match keep {
        None => "This game now follows the server-wide setting for old versions.".to_string(),
        Some(0) => "This game keeps all its versions.".to_string(),
        Some(n) => format!(
            "This game keeps its newest {n} version(s) per platform and channel. \
             Older ones are removed automatically within the hour, or now with \"Remove now\"."
        ),
    };
    flash_success(back, message)
}

/// Apply a game's setting right away.
#[post("/admin/games/<id>/prune-versions")]
pub async fn prune_game(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    let game = library::get_game(&state.pool, id).await?;
    let removed = cleanup::prune_game(&state.pool, &state.config, &game).await?;
    flash_success(
        game_url(id, "versions"),
        if removed.is_empty() {
            "No versions to remove.".to_string()
        } else {
            format!(
                "Removed {}. Storage they alone used is freed by the daily cleanup.",
                removed.join(", ")
            )
        },
    )
}

/// The server-wide "keep the newest N" (empty or 0: keep all).
#[post("/admin/old-versions/keep", data = "<form>")]
pub async fn set_default_keep(
    state: &State<AppState>,
    _admin: AdminUser,
    form: Form<KeepForm>,
) -> FormResult {
    let keep = match cleanup::parse_keep(&form.keep) {
        Ok(keep) => keep.unwrap_or(0),
        Err(error) => return flash_error("/admin/libraries", error),
    };
    cleanup::set_default_keep(&state.pool, keep).await?;
    flash_success(
        "/admin/libraries",
        if keep == 0 {
            "Games keep all their versions unless set otherwise on their page.".to_string()
        } else {
            format!(
                "Games keep their newest {keep} version(s) per platform and channel unless \
                 set otherwise on their page."
            )
        },
    )
}

/// Apply every game's setting right away.
#[post("/admin/old-versions/prune")]
pub async fn prune_all(state: &State<AppState>, _admin: AdminUser) -> FormResult {
    let removed = cleanup::prune_all(&state.pool, &state.config).await?;
    flash_success(
        "/admin/libraries",
        format!(
            "Removed {removed} old version(s). Storage they alone used is freed by the daily \
             cleanup."
        ),
    )
}
