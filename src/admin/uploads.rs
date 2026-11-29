//! Uploads in progress from desktop clients.

use rocket::request::FlashMessage;
use rocket::{get, post, State};
use rocket_dyn_templates::{context, Template};

use crate::auth::AdminUser;
use crate::error::Result;
use crate::state::AppState;
use crate::web::{flash_success, flash_view, FormResult};

#[get("/admin/uploads")]
pub async fn uploads_page(
    state: &State<AppState>,
    admin: AdminUser,
    flash: Option<FlashMessage<'_>>,
) -> Result<Template> {
    let uploads = crate::uploads::list(&state.pool).await?;
    Ok(Template::render(
        "admin/uploads",
        context! {
            title: "Uploads",
            section: "uploads",
            user: &admin.0,
            uploads,
            expire_days: crate::uploads::EXPIRE_AFTER.whole_days(),
            flash: flash_view(flash),
        },
    ))
}

#[post("/admin/uploads/<id>/cancel")]
pub async fn cancel_upload(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    let upload = crate::uploads::get(&state.pool, id).await?;
    crate::uploads::delete_upload(&state.pool, &upload).await?;
    flash_success(
        "/admin/uploads",
        format!(
            "Cancelled the upload of {}/{}.",
            upload.game_folder, upload.version_name
        ),
    )
}
