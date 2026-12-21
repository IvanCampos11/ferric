//! Player-facing cloud save pages: the save history (every snapshot, per
//! game), downloading a snapshot as a zip, restoring an older one, and
//! deleting all cloud saves for a game. Admins can open any player's
//! history from the Users page.

use rocket::form::Form;
use rocket::http::Header;
use rocket::request::FlashMessage;
use rocket::{get, post, routes, FromForm, Responder, Route, State};
use rocket_dyn_templates::{context, Template};

use super::api::{open_snapshot, RangeHeader, SaveFile};
use crate::auth::{AdminUser, CurrentUser};
use crate::error::{Error, Result};
use crate::state::AppState;
use crate::web::{flash_error, flash_success, flash_view, FormResult};

pub fn routes() -> Vec<Route> {
    routes![history, user_history, download, restore, delete_all]
}

fn ensure_enabled(state: &AppState) -> Result<()> {
    if state.config.saves.enabled {
        Ok(())
    } else {
        Err(Error::NotFound)
    }
}

/// Where the history of `owner_id`'s saves is shown to `viewer`.
fn history_url(viewer: &CurrentUser, owner_id: &str) -> String {
    if viewer.id == owner_id {
        "/saves".into()
    } else {
        format!("/admin/users/{owner_id}/saves")
    }
}

/// The signed-in player's cloud save history.
#[get("/saves")]
pub async fn history(
    state: &State<AppState>,
    user: CurrentUser,
    flash: Option<FlashMessage<'_>>,
) -> Result<Template> {
    ensure_enabled(state)?;
    render_history(state, &user, &user.0, flash).await
}

/// Any player's cloud save history, for admins.
#[get("/admin/users/<user_id>/saves")]
pub async fn user_history(
    state: &State<AppState>,
    admin: AdminUser,
    user_id: &str,
    flash: Option<FlashMessage<'_>>,
) -> Result<Template> {
    ensure_enabled(state)?;
    let owner = crate::auth::find_user(&state.pool, user_id)
        .await?
        .ok_or(Error::NotFound)?;
    render_history(state, &CurrentUser(admin.0), &owner, flash).await
}

async fn render_history(
    state: &AppState,
    viewer: &CurrentUser,
    owner: &crate::auth::User,
    flash: Option<FlashMessage<'_>>,
) -> Result<Template> {
    let games = super::history::by_game(&state.pool, &owner.id).await?;
    let own = viewer.id == owner.id;
    Ok(Template::render(
        "saves",
        context! {
            title: if own { "Cloud saves".to_string() } else { format!("Cloud saves: {}", owner.display_name) },
            user: &viewer.0,
            owner,
            own,
            games,
            usage: super::usage(&state.pool, &owner.id).await?,
            quota: state.config.saves.quota_mib.saturating_mul(1024 * 1024),
            keep: state.config.saves.keep,
            flash: flash_view(flash),
        },
    ))
}

/// The player's own snapshot, or any player's for an admin.
async fn visible_snapshot(
    state: &AppState,
    user: &CurrentUser,
    id: &str,
) -> Result<super::Snapshot> {
    if user.is_admin {
        super::history::get_any(&state.pool, id).await
    } else {
        super::get(&state.pool, &user.id, id).await
    }
}

#[derive(Responder)]
pub struct Download {
    file: SaveFile,
    disposition: Header<'static>,
}

#[get("/saves/<id>/download")]
pub async fn download(
    state: &State<AppState>,
    user: CurrentUser,
    range: RangeHeader,
    id: &str,
) -> Result<Download> {
    ensure_enabled(state)?;
    let snapshot = visible_snapshot(state, &user, id).await?;
    let game = crate::library::get_game(&state.pool, &snapshot.game_id).await?;
    let date = snapshot
        .created_at
        .format(time::macros::format_description!(
            "[year]-[month]-[day]_[hour][minute]"
        ))
        .unwrap_or_default();
    Ok(Download {
        file: open_snapshot(state, &snapshot, &range).await?,
        // Slugs are [a-z0-9-], so the name needs no quoting or escaping.
        disposition: Header::new(
            "Content-Disposition",
            format!("attachment; filename=\"{}-saves-{date}.zip\"", game.slug),
        ),
    })
}

/// Make an older snapshot the cloud version again. It's stored as a new
/// snapshot, so every device downloads it on its next sync.
#[post("/saves/<id>/restore")]
pub async fn restore(state: &State<AppState>, user: CurrentUser, id: &str) -> FormResult {
    ensure_enabled(state)?;
    let snapshot = visible_snapshot(state, &user, id).await?;
    let back = history_url(&user, &snapshot.user_id);
    match super::history::restore(&state.pool, &state.config, &state.stores, &snapshot).await {
        Ok(_) => flash_success(
            back,
            "Restored. It's the cloud version now; devices download it on their next sync \
             (a device with unsynced changes asks which saves to keep).",
        ),
        // Over quota or out of space: say so on the page.
        Err(Error::InsufficientStorage(message)) => flash_error(back, Error::BadRequest(message)),
        Err(error) => flash_error(back, error),
    }
}

#[derive(FromForm)]
pub struct DeleteForm {
    confirm: bool,
}

#[post("/games/<slug>/saves/delete", data = "<form>")]
pub async fn delete_all(
    state: &State<AppState>,
    user: CurrentUser,
    slug: &str,
    form: Form<DeleteForm>,
) -> FormResult {
    let game = crate::library::get_game_by_slug(&state.pool, slug).await?;
    let back = format!("/games/{slug}");
    if !form.confirm {
        return flash_error(
            back,
            Error::bad_request("Tick the box to confirm deleting your cloud saves."),
        );
    }
    let removed = super::delete_all(&state.pool, &state.stores, &user.id, &game.id).await?;
    flash_success(
        back,
        format!(
            "Deleted {removed} cloud save snapshot{}. Saves on your devices are untouched.",
            if removed == 1 { "" } else { "s" }
        ),
    )
}
