//! Artwork sources: the SteamGridDB API key.

use rocket::form::Form;
use rocket::request::FlashMessage;
use rocket::{get, post, FromForm, State};
use rocket_dyn_templates::{context, Template};

use crate::auth::AdminUser;
use crate::state::AppState;
use crate::web::{flash_error, flash_success, flash_view, FormResult};

const PAGE: &str = "/admin/artwork";

#[get("/admin/artwork")]
pub fn artwork_page(
    state: &State<AppState>,
    admin: AdminUser,
    flash: Option<FlashMessage<'_>>,
) -> Template {
    // The key itself never goes to the template.
    let key = &state.steamgriddb_key;
    Template::render(
        "admin/artwork",
        context! {
            title: "Artwork",
            section: "artwork",
            user: &admin.0,
            source: key.source(),
            saved: key.is_saved(),
            unreadable: key.is_unreadable(),
            lookups_enabled: state.config.metadata.enabled,
            flash: flash_view(flash),
        },
    )
}

/// Not `Debug` or `Serialize`, so the key can't be printed or echoed.
#[derive(FromForm)]
pub struct KeyForm {
    #[field(default = String::new())]
    api_key: String,
}

#[post("/admin/artwork/steamgriddb", data = "<form>")]
pub async fn save_steamgriddb_key(
    state: &State<AppState>,
    _admin: AdminUser,
    form: Form<KeyForm>,
) -> FormResult {
    let saved = state
        .steamgriddb_key
        .save(&state.pool, &state.config.data_dir, &form.api_key)
        .await;
    match saved {
        Ok(()) => flash_success(
            PAGE,
            "SteamGridDB key saved. New lookups use it right away.",
        ),
        Err(error) => flash_error(PAGE, error),
    }
}

#[post("/admin/artwork/steamgriddb/delete")]
pub async fn remove_steamgriddb_key(state: &State<AppState>, _admin: AdminUser) -> FormResult {
    state.steamgriddb_key.remove(&state.pool).await?;
    flash_success(PAGE, "Removed the saved SteamGridDB key.")
}
