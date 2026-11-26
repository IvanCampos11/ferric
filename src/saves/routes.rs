//! Player-facing cloud save pages: download a snapshot as a zip, or delete
//! all cloud saves for a game. Shown on the game page.

use rocket::form::Form;
use rocket::http::Header;
use rocket::{get, post, routes, FromForm, Responder, Route, State};

use super::api::{open_snapshot, SaveFile};
use crate::auth::CurrentUser;
use crate::error::{Error, Result};
use crate::state::AppState;
use crate::web::{flash_error, flash_success, FormResult};

pub fn routes() -> Vec<Route> {
    routes![download, delete_all]
}

#[derive(Responder)]
pub struct Download {
    file: SaveFile,
    disposition: Header<'static>,
}

#[get("/saves/<id>/download")]
pub async fn download(state: &State<AppState>, user: CurrentUser, id: &str) -> Result<Download> {
    if !state.config.saves.enabled {
        return Err(Error::NotFound);
    }
    let snapshot = super::get(&state.pool, &user.id, id).await?;
    let game = crate::library::get_game(&state.pool, &snapshot.game_id).await?;
    let date = snapshot
        .created_at
        .format(time::macros::format_description!(
            "[year]-[month]-[day]_[hour][minute]"
        ))
        .unwrap_or_default();
    Ok(Download {
        file: open_snapshot(state, &snapshot).await?,
        // Slugs are [a-z0-9-], so the name needs no quoting or escaping.
        disposition: Header::new(
            "Content-Disposition",
            format!("attachment; filename=\"{}-saves-{date}.zip\"", game.slug),
        ),
    })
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
    let removed = super::delete_all(&state.pool, &state.config, &user.id, &game.id).await?;
    flash_success(
        back,
        format!(
            "Deleted {removed} cloud save snapshot{}. Saves on your devices are untouched.",
            if removed == 1 { "" } else { "s" }
        ),
    )
}
