//! Game requests from players (see `requests`).

use rocket::form::Form;
use rocket::request::FlashMessage;
use rocket::{get, post, FromForm, State};
use rocket_dyn_templates::{context, Template};

use crate::auth::AdminUser;
use crate::error::{Error, Result};
use crate::requests::{self, Status};
use crate::state::AppState;
use crate::web::{flash_success, flash_view, FormResult};

#[get("/admin/requests?<status>")]
pub async fn requests_page(
    state: &State<AppState>,
    admin: AdminUser,
    status: Option<&str>,
    flash: Option<FlashMessage<'_>>,
) -> Result<Template> {
    let status = status.and_then(Status::parse).unwrap_or(Status::Open);
    let requests = requests::list_by_status(&state.pool, status).await?;
    Ok(Template::render(
        "admin/requests",
        context! {
            title: "Requests",
            section: "requests",
            user: &admin.0,
            status: status.as_str(),
            requests,
            flash: flash_view(flash),
        },
    ))
}

#[derive(FromForm)]
pub struct StatusForm {
    status: String,
}

#[post("/admin/requests/<id>/status", data = "<form>")]
pub async fn set_request_status(
    state: &State<AppState>,
    _admin: AdminUser,
    id: &str,
    form: Form<StatusForm>,
) -> FormResult {
    let status = Status::parse(&form.status).ok_or_else(|| Error::bad_request("unknown status"))?;
    requests::set_status(&state.pool, id, status).await?;
    let message = match status {
        Status::Open => "Request reopened.",
        Status::Added => "Marked as added.",
        Status::Declined => "Request declined.",
    };
    flash_success("/admin/requests", message)
}

#[post("/admin/requests/<id>/delete")]
pub async fn delete_request(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    requests::delete(&state.pool, id).await?;
    flash_success("/admin/requests", "Request deleted.")
}
