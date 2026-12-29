//! The player's page: ask for a game and follow your own requests.

use rocket::form::Form;
use rocket::request::FlashMessage;
use rocket::{get, post, routes, FromForm, Route, State};
use rocket_dyn_templates::{context, Template};

use crate::auth::CurrentUser;
use crate::error::Result;
use crate::state::AppState;
use crate::web::{flash_error, flash_success, flash_view, FormResult};

pub fn routes() -> Vec<Route> {
    routes![requests_page, submit_request]
}

#[get("/requests")]
pub async fn requests_page(
    state: &State<AppState>,
    user: CurrentUser,
    flash: Option<FlashMessage<'_>>,
) -> Result<Template> {
    let requests = super::list_for_user(&state.pool, &user.id).await?;
    let open = super::open_count(&state.pool, &user.id).await?;
    Ok(Template::render(
        "requests",
        context! {
            title: "Requests",
            user: &user.0,
            requests,
            full: open >= super::MAX_OPEN,
            max_open: super::MAX_OPEN,
            max_title: super::MAX_TITLE,
            max_note: super::MAX_NOTE,
            flash: flash_view(flash),
        },
    ))
}

#[derive(FromForm)]
pub struct RequestForm {
    title: String,
    note: String,
}

/// The request always belongs to the signed-in user.
#[post("/requests", data = "<form>")]
pub async fn submit_request(
    state: &State<AppState>,
    user: CurrentUser,
    form: Form<RequestForm>,
) -> FormResult {
    if let Err(error) = super::create(&state.pool, &user.id, &form.title, &form.note).await {
        return flash_error("/requests", error);
    }
    flash_success("/requests", "Request sent.")
}
