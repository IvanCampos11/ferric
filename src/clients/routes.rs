//! Browser side of device pairing: enter the code, confirm, approve.

use rocket::form::Form;
use rocket::request::FlashMessage;
use rocket::response::{Flash, Redirect};
use rocket::{get, post, routes, uri, FromForm, Route, State};
use rocket_dyn_templates::{context, Template};

use crate::auth::CurrentUser;
use crate::error::{Error, Result};
use crate::rate_limit::ClientIp;
use crate::state::AppState;
use crate::util::format_user_code;
use crate::web::{flash_error, flash_success, flash_view, FormResult};

pub fn routes() -> Vec<Route> {
    routes![device_page, device_lookup, confirm_page, approve, deny]
}

#[get("/device?<code>")]
pub fn device_page(
    user: CurrentUser,
    code: Option<String>,
    flash: Option<FlashMessage<'_>>,
) -> Template {
    Template::render(
        "device",
        context! { title: "Pair a device", user: &user.0, code, flash: flash_view(flash) },
    )
}

#[derive(FromForm)]
pub struct CodeForm {
    code: String,
}

#[post("/device", data = "<form>")]
pub async fn device_lookup(
    state: &State<AppState>,
    _user: CurrentUser,
    ip: ClientIp,
    form: Form<CodeForm>,
) -> Result<std::result::Result<Redirect, Flash<Redirect>>> {
    let back = uri!(device_page(code = None::<String>)).to_string();
    let found = match state.limits.pairing.check(&ip.0) {
        Ok(()) => super::find_pairing(&state.pool, &form.code).await?,
        Err(error) => return flash_error(back, error).map(Err),
    };
    match found {
        Some(request) => Ok(Ok(Redirect::to(uri!(confirm_page(
            code = request.user_code
        ))))),
        None => flash_error(
            back,
            Error::bad_request("That code is invalid or has expired."),
        )
        .map(Err),
    }
}

#[get("/device/confirm?<code>")]
pub async fn confirm_page(
    state: &State<AppState>,
    user: CurrentUser,
    ip: ClientIp,
    code: String,
) -> Result<Template> {
    state.limits.pairing.check(&ip.0)?;
    let request = super::find_pairing(&state.pool, &code)
        .await?
        .ok_or_else(|| Error::bad_request("That code is invalid or has expired."))?;
    let display_code = format_user_code(&request.user_code);
    Ok(Template::render(
        "device_confirm",
        context! { title: "Approve device", user: &user.0, request, display_code },
    ))
}

#[post("/device/approve", data = "<form>")]
pub async fn approve(
    state: &State<AppState>,
    user: CurrentUser,
    form: Form<CodeForm>,
) -> FormResult {
    let Some(request) = super::find_pairing(&state.pool, &form.code).await? else {
        return flash_error(
            "/device",
            Error::bad_request("That code is invalid or has expired."),
        );
    };
    if let Err(error) = super::approve_pairing(&state.pool, &form.code, &user.id).await {
        return flash_error("/device", error);
    }
    flash_success(
        "/account",
        format!(
            "Approved \"{}\". It will finish signing in automatically.",
            request.client_name
        ),
    )
}

#[post("/device/deny", data = "<form>")]
pub async fn deny(state: &State<AppState>, _user: CurrentUser, form: Form<CodeForm>) -> FormResult {
    super::deny_pairing(&state.pool, &form.code).await?;
    flash_success("/", "Pairing request denied.")
}
