//! Login, logout, invite registration and the account page.

use rocket::form::Form;
use rocket::http::CookieJar;
use rocket::request::FlashMessage;
use rocket::response::Redirect;
use rocket::{get, post, routes, uri, Either, FromForm, Route, State};
use rocket_dyn_templates::{context, Template};

use super::{CurrentUser, NewUser, SESSION_COOKIE};
use crate::error::{Error, Result};
use crate::rate_limit::ClientIp;
use crate::state::AppState;
use crate::web::{
    clear_session_cookie, flash_error, flash_success, flash_view, set_session_cookie, FormResult,
};
use crate::{auth, clients};

pub fn routes() -> Vec<Route> {
    routes![
        login_page,
        login,
        logout,
        register_page,
        register,
        account_page,
        change_password,
        revoke_client,
    ]
}

#[get("/login?<next>")]
pub fn login_page(
    user: Option<CurrentUser>,
    next: Option<String>,
    flash: Option<FlashMessage<'_>>,
) -> Either<Template, Redirect> {
    if user.is_some() {
        return Either::Right(Redirect::to(auth::safe_next(next.as_deref())));
    }
    Either::Left(Template::render(
        "login",
        context! { title: "Sign in", next, flash: flash_view(flash) },
    ))
}

#[derive(FromForm)]
pub struct LoginForm {
    username: String,
    password: String,
    next: Option<String>,
}

#[post("/login", data = "<form>")]
pub async fn login(
    state: &State<AppState>,
    ip: ClientIp,
    cookies: &CookieJar<'_>,
    form: Form<LoginForm>,
) -> FormResult {
    let form = form.into_inner();
    let back = uri!(login_page(next = form.next.clone())).to_string();

    if let Err(error) = state.limits.login.check(&ip.0) {
        return flash_error(back, error);
    }

    let user = match auth::authenticate(&state.pool, &form.username, &form.password).await {
        Ok(user) => user,
        Err(Error::Unauthorized) => {
            return flash_error(back, Error::bad_request("Invalid username or password."))
        }
        Err(Error::Forbidden) => {
            return flash_error(back, Error::bad_request("This account is disabled."))
        }
        Err(error) => return Err(error),
    };

    let token =
        auth::create_session(&state.pool, &user.id, state.config.auth.session_ttl_days).await?;
    set_session_cookie(cookies, &state.config, token);
    tracing::info!(username = %user.username, "user signed in");
    flash_success(auth::safe_next(form.next.as_deref()), "Signed in.")
}

#[post("/logout")]
pub async fn logout(state: &State<AppState>, cookies: &CookieJar<'_>) -> Result<Redirect> {
    if let Some(cookie) = cookies.get(SESSION_COOKIE) {
        auth::delete_session(&state.pool, cookie.value()).await?;
    }
    clear_session_cookie(cookies);
    Ok(Redirect::to(uri!(login_page(next = None::<String>))))
}

#[get("/register?<token>")]
pub async fn register_page(
    state: &State<AppState>,
    token: String,
    flash: Option<FlashMessage<'_>>,
) -> Result<Template> {
    if !auth::invite_is_valid(&state.pool, &token).await? {
        return Err(Error::bad_request(
            "This invite link is invalid, already used, or expired.",
        ));
    }
    Ok(Template::render(
        "register",
        context! { title: "Create account", token, flash: flash_view(flash) },
    ))
}

#[derive(FromForm)]
pub struct RegisterForm {
    token: String,
    username: String,
    display_name: Option<String>,
    password: String,
    password_confirm: String,
}

#[post("/register", data = "<form>")]
pub async fn register(
    state: &State<AppState>,
    ip: ClientIp,
    cookies: &CookieJar<'_>,
    form: Form<RegisterForm>,
) -> FormResult {
    let form = form.into_inner();
    let back = uri!(register_page(token = &form.token)).to_string();

    let result = async {
        state.limits.login.check(&ip.0)?;
        if form.password != form.password_confirm {
            return Err(Error::bad_request("Passwords do not match."));
        }
        auth::redeem_invite(
            &state.pool,
            &form.token,
            NewUser {
                username: form.username,
                display_name: form.display_name,
                password: form.password,
                is_admin: false, // decided by the invite
            },
        )
        .await
    }
    .await;

    let user = match result {
        Ok(user) => user,
        Err(error) => return flash_error(back, error),
    };

    let token =
        auth::create_session(&state.pool, &user.id, state.config.auth.session_ttl_days).await?;
    set_session_cookie(cookies, &state.config, token);
    tracing::info!(username = %user.username, admin = user.is_admin, "account created from invite");
    flash_success("/", format!("Welcome, {}!", user.display_name))
}

#[get("/account")]
pub async fn account_page(
    state: &State<AppState>,
    user: CurrentUser,
    flash: Option<FlashMessage<'_>>,
) -> Result<Template> {
    let clients = clients::list_for_user(&state.pool, &user.id).await?;
    let save_usage = crate::saves::usage(&state.pool, &user.id).await?;
    let quota_mib = state.config.saves.quota_mib;
    Ok(Template::render(
        "account",
        context! {
            title: "Account",
            user: &user.0,
            clients,
            save_usage: i64::try_from(save_usage).unwrap_or(i64::MAX),
            save_quota: i64::try_from(quota_mib.saturating_mul(1024 * 1024)).unwrap_or(i64::MAX),
            saves_enabled: state.config.saves.enabled,
            flash: flash_view(flash),
        },
    ))
}

#[derive(FromForm)]
pub struct PasswordForm {
    current_password: String,
    new_password: String,
    new_password_confirm: String,
}

#[post("/account/password", data = "<form>")]
pub async fn change_password(
    state: &State<AppState>,
    user: CurrentUser,
    ip: ClientIp,
    cookies: &CookieJar<'_>,
    form: Form<PasswordForm>,
) -> FormResult {
    let result = async {
        state.limits.login.check(&ip.0)?;
        if form.new_password != form.new_password_confirm {
            return Err(Error::bad_request("New passwords do not match."));
        }
        if !auth::password::verify(form.current_password.clone(), user.password_hash.clone())
            .await?
        {
            return Err(Error::bad_request("Current password is incorrect."));
        }
        auth::set_password(&state.pool, &user.id, &form.new_password).await
    }
    .await;

    if let Err(error) = result {
        return flash_error("/account", error);
    }

    // set_password signed out every session; keep this browser signed in.
    let token =
        auth::create_session(&state.pool, &user.id, state.config.auth.session_ttl_days).await?;
    set_session_cookie(cookies, &state.config, token);
    flash_success(
        "/account",
        "Password changed. Other browser sessions were signed out.",
    )
}

#[post("/account/clients/<id>/revoke")]
pub async fn revoke_client(state: &State<AppState>, user: CurrentUser, id: &str) -> FormResult {
    clients::revoke(&state.pool, id, &user.id).await?;
    flash_success("/account", "Client revoked.")
}
