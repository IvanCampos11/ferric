//! Admin → Trash: deleted games and users, until they are removed for good.

use rocket::request::FlashMessage;
use rocket::{get, post, State};
use rocket_dyn_templates::{context, Template};
use serde::Serialize;
use time::OffsetDateTime;

use crate::auth::{self, AdminUser};
use crate::error::{Error, Result};
use crate::library;
use crate::state::AppState;
use crate::web::{flash_error, flash_success, flash_view, FormResult};

/// A trashed item and the day the cleanup removes it.
#[derive(Serialize)]
struct Row<T: Serialize> {
    #[serde(flatten)]
    item: T,
    purge_on: String,
}

fn purge_on(deleted_at: OffsetDateTime, keep_days: u32) -> String {
    (deleted_at + time::Duration::days(i64::from(keep_days)))
        .date()
        .to_string()
}

#[get("/admin/trash")]
pub async fn trash_page(
    state: &State<AppState>,
    admin: AdminUser,
    flash: Option<FlashMessage<'_>>,
) -> Result<Template> {
    let keep_days = state.config.trash.keep_days;
    let games: Vec<_> = library::trash::list_trashed(&state.pool)
        .await?
        .into_iter()
        .map(|game| Row {
            purge_on: purge_on(game.deleted_at, keep_days),
            item: game,
        })
        .collect();
    let users: Vec<_> = auth::trash::list_trashed(&state.pool)
        .await?
        .into_iter()
        .map(|user| Row {
            purge_on: purge_on(user.deleted_at, keep_days),
            item: user,
        })
        .collect();
    Ok(Template::render(
        "admin/trash",
        context! {
            section: "trash",
            title: "Trash",
            user: &admin.0,
            games,
            users,
            keep_days,
            flash: flash_view(flash),
        },
    ))
}

#[post("/admin/trash/games/<id>/restore")]
pub async fn restore_game(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    match library::trash::restore_game(&state.pool, &state.config, id).await {
        Ok(()) => flash_success(format!("/admin/games/{id}"), "Game restored."),
        Err(error) => flash_error("/admin/trash", error),
    }
}

#[post("/admin/trash/games/<id>/purge")]
pub async fn purge_game(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    match library::trash::purge_game(&state.pool, &state.config, &state.stores, id).await {
        Ok(()) => flash_success("/admin/trash", "Game removed for good."),
        Err(error) => flash_error("/admin/trash", error),
    }
}

#[post("/admin/trash/users/<id>/restore")]
pub async fn restore_user(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    match auth::trash::restore_user(&state.pool, id).await {
        Ok(()) => flash_success("/admin/users", "User restored. They can sign in again."),
        Err(error) => flash_error("/admin/trash", error),
    }
}

#[post("/admin/trash/users/<id>/purge")]
pub async fn purge_user(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    match auth::trash::purge_user(&state.pool, id).await {
        Ok(()) => flash_success("/admin/trash", "User removed for good."),
        Err(error) => flash_error("/admin/trash", error),
    }
}

/// What deleting a user does, before they confirm.
#[get("/admin/users/<id>/delete")]
pub async fn delete_user_page(
    state: &State<AppState>,
    admin: AdminUser,
    id: &str,
    flash: Option<FlashMessage<'_>>,
) -> Result<Template> {
    let account = auth::find_user(&state.pool, id)
        .await?
        .ok_or(Error::NotFound)?;
    let (save_count, save_games) = auth::trash::save_counts(&state.pool, id).await?;
    Ok(Template::render(
        "admin/user_delete",
        context! {
            section: "users",
            title: format!("Delete {}", account.username),
            user: &admin.0,
            account,
            save_count,
            save_games,
            keep_days: state.config.trash.keep_days,
            flash: flash_view(flash),
        },
    ))
}

#[post("/admin/users/<id>/delete")]
pub async fn delete_user(state: &State<AppState>, admin: AdminUser, id: &str) -> FormResult {
    if id == admin.id {
        return flash_error(
            "/admin/users",
            Error::bad_request("You can't delete yourself."),
        );
    }
    match auth::trash::trash_user(&state.pool, id).await {
        Ok(()) => flash_success(
            "/admin/users",
            format!(
                "User moved to the trash. Restore them under Admin > Trash within {} days.",
                state.config.trash.keep_days
            ),
        ),
        Err(error) => flash_error("/admin/users", error),
    }
}
