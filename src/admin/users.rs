//! Users and invites.

use rocket::form::Form;
use rocket::request::FlashMessage;
use rocket::{get, post, FromForm, State};
use rocket_dyn_templates::{context, Template};
use serde::Serialize;

use crate::auth::{self, AdminUser};
use crate::error::{Error, Result};
use crate::state::AppState;
use crate::web::{flash_error, flash_success, flash_view, FlashView, FormResult};

#[derive(Serialize)]
struct NewInvite {
    url: String,
    is_admin: bool,
}

async fn render(
    state: &AppState,
    admin: &AdminUser,
    flash: Option<FlashView>,
    new_invite: Option<NewInvite>,
) -> Result<Template> {
    let users = auth::list_users(&state.pool).await?;
    let devices: Vec<(String, i64)> = sqlx::query_as(
        "SELECT user_id, COUNT(*) FROM clients WHERE revoked_at IS NULL GROUP BY user_id",
    )
    .fetch_all(&state.pool)
    .await?;
    let devices: std::collections::HashMap<String, i64> = devices.into_iter().collect();
    let rows: Vec<UserRow> = users
        .into_iter()
        .map(|user| UserRow {
            devices: devices.get(&user.id).copied().unwrap_or(0),
            user,
        })
        .collect();
    let invites = auth::list_invites(&state.pool).await?;
    let open_invites = invites
        .iter()
        .filter(|invite| invite.used_at.is_none())
        .count();
    Ok(Template::render(
        "admin/users",
        context! {
            title: "Users",
            section: "users",
            user: &admin.0,
            users: rows,
            invites,
            open_invites,
            new_invite,
            invite_ttl_days: state.config.auth.invite_ttl_days,
            saves_enabled: state.config.saves.enabled,
            flash,
        },
    ))
}

#[derive(Serialize)]
struct UserRow {
    #[serde(flatten)]
    user: auth::User,
    /// Paired desktop clients.
    devices: i64,
}

#[get("/admin/users")]
pub async fn users_page(
    state: &State<AppState>,
    admin: AdminUser,
    flash: Option<FlashMessage<'_>>,
) -> Result<Template> {
    render(state, &admin, flash_view(flash), None).await
}

#[derive(FromForm)]
pub struct InviteForm {
    is_admin: bool,
}

/// Shows the new link right on the page (only once): it's a secret, so it
/// isn't passed through a cookie.
#[post("/admin/invites", data = "<form>")]
pub async fn create_invite(
    state: &State<AppState>,
    admin: AdminUser,
    form: Form<InviteForm>,
) -> Result<Template> {
    let token = auth::create_invite(
        &state.pool,
        Some(&admin.id),
        form.is_admin,
        state.config.auth.invite_ttl_days,
    )
    .await?;
    let invite = NewInvite {
        url: auth::invite_url(&state.config.server.public_url, &token),
        is_admin: form.is_admin,
    };
    render(state, &admin, None, Some(invite)).await
}

#[post("/admin/invites/<id>/delete")]
pub async fn delete_invite(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    auth::delete_invite(&state.pool, id).await?;
    flash_success("/admin/users", "Invite deleted.")
}

fn not_yourself(admin: &AdminUser, id: &str, action: &str) -> Result<()> {
    if id == admin.id {
        Err(Error::bad_request(format!("You can't {action} yourself.")))
    } else {
        Ok(())
    }
}

#[post("/admin/users/<id>/disable")]
pub async fn disable_user(state: &State<AppState>, admin: AdminUser, id: &str) -> FormResult {
    if let Err(error) = not_yourself(&admin, id, "disable") {
        return flash_error("/admin/users", error);
    }
    auth::set_disabled(&state.pool, id, true).await?;
    flash_success("/admin/users", "User disabled and signed out everywhere.")
}

#[post("/admin/users/<id>/enable")]
pub async fn enable_user(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    auth::set_disabled(&state.pool, id, false).await?;
    flash_success("/admin/users", "User enabled.")
}

#[post("/admin/users/<id>/promote")]
pub async fn promote_user(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    auth::set_admin(&state.pool, id, true).await?;
    flash_success("/admin/users", "User is now an admin.")
}

/// Admins can't demote themselves, so at least one admin always remains.
#[post("/admin/users/<id>/demote")]
pub async fn demote_user(state: &State<AppState>, admin: AdminUser, id: &str) -> FormResult {
    if let Err(error) = not_yourself(&admin, id, "demote") {
        return flash_error("/admin/users", error);
    }
    auth::set_admin(&state.pool, id, false).await?;
    flash_success("/admin/users", "User is no longer an admin.")
}
