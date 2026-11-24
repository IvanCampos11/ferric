//! Admin pages: library import, game/version management, users and invites.

use rocket::form::Form;
use rocket::request::FlashMessage;
use rocket::{get, post, routes, uri, FromForm, Route, State};
use rocket_dyn_templates::{context, Template};

use crate::auth::{self, AdminUser};
use crate::error::Result;
use crate::library::{self, scan, NewVersion, Platform};
use crate::state::AppState;
use crate::web::{flash_error, flash_success, flash_view, FormResult};

pub fn routes() -> Vec<Route> {
    routes![
        dashboard,
        import_game,
        game_page,
        update_game,
        archive_game,
        unarchive_game,
        import_version,
        rescan_version,
        delete_version,
        create_invite,
        delete_invite,
        disable_user,
        enable_user,
    ]
}

#[get("/admin")]
pub async fn dashboard(
    state: &State<AppState>,
    admin: AdminUser,
    flash: Option<FlashMessage<'_>>,
) -> Result<Template> {
    let libraries = scan::scan_libraries(&state.pool, &state.config).await?;
    let games = library::list_games(&state.pool, true).await?;
    let users = auth::list_users(&state.pool).await?;
    let invites = auth::list_invites(&state.pool).await?;
    Ok(Template::render(
        "admin/index",
        context! {
            title: "Admin",
            user: &admin.0,
            libraries,
            games,
            users,
            invites,
            invite_ttl_days: state.config.auth.invite_ttl_days,
            flash: flash_view(flash),
        },
    ))
}

// ---------------------------------------------------------------- games

#[derive(FromForm)]
pub struct ImportGameForm {
    library_id: String,
    folder: String,
    title: String,
}

#[post("/admin/games/import", data = "<form>")]
pub async fn import_game(
    state: &State<AppState>,
    _admin: AdminUser,
    form: Form<ImportGameForm>,
) -> FormResult {
    match library::import_game(
        &state.pool,
        &state.config,
        &form.library_id,
        &form.folder,
        &form.title,
    )
    .await
    {
        Ok(game) => flash_success(
            uri!(game_page(id = &game.id)).to_string(),
            format!(
                "Imported \"{}\". Now import at least one version.",
                game.title
            ),
        ),
        Err(error) => flash_error("/admin", error),
    }
}

#[get("/admin/games/<id>")]
pub async fn game_page(
    state: &State<AppState>,
    admin: AdminUser,
    id: &str,
    flash: Option<FlashMessage<'_>>,
) -> Result<Template> {
    let game = library::get_game(&state.pool, id).await?;
    let versions = library::list_versions(&state.pool, id).await?;
    let (unimported, scan_error) =
        match scan::unimported_versions(&state.pool, &state.config, &game).await {
            Ok(folders) => (folders, None),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };
    let platforms: Vec<&str> = Platform::ALL.iter().map(|p| p.as_str()).collect();
    Ok(Template::render(
        "admin/game",
        context! {
            title: &game.title,
            user: &admin.0,
            game: &game,
            versions,
            unimported,
            scan_error,
            platforms,
            flash: flash_view(flash),
        },
    ))
}

#[derive(FromForm)]
pub struct GameForm {
    title: String,
    slug: String,
    description: Option<String>,
}

#[post("/admin/games/<id>", data = "<form>")]
pub async fn update_game(
    state: &State<AppState>,
    _admin: AdminUser,
    id: &str,
    form: Form<GameForm>,
) -> FormResult {
    let back = uri!(game_page(id = id)).to_string();
    match library::update_game(
        &state.pool,
        id,
        &form.title,
        &form.slug,
        form.description.as_deref(),
    )
    .await
    {
        Ok(()) => flash_success(back, "Saved."),
        Err(error) => flash_error(back, error),
    }
}

#[post("/admin/games/<id>/archive")]
pub async fn archive_game(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    library::set_game_archived(&state.pool, id, true).await?;
    flash_success(
        uri!(game_page(id = id)).to_string(),
        "Archived. Players can no longer see it.",
    )
}

#[post("/admin/games/<id>/unarchive")]
pub async fn unarchive_game(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    library::set_game_archived(&state.pool, id, false).await?;
    flash_success(uri!(game_page(id = id)).to_string(), "Restored.")
}

// ------------------------------------------------------------- versions

#[derive(FromForm)]
pub struct VersionForm {
    name: String,
    platform: Platform,
    launch_command: String,
    setup_command: Option<String>,
}

#[post("/admin/games/<id>/versions", data = "<form>")]
pub async fn import_version(
    state: &State<AppState>,
    _admin: AdminUser,
    id: &str,
    form: Form<VersionForm>,
) -> FormResult {
    let back = uri!(game_page(id = id)).to_string();
    let game = library::get_game(&state.pool, id).await?;
    let input = NewVersion {
        name: &form.name,
        platform: form.platform,
        launch_command: &form.launch_command,
        setup_command: form.setup_command.as_deref(),
    };
    match library::import_version(&state.pool, &state.config, &game, input).await {
        Ok(version) => {
            state.manifests.enqueue(&version.id);
            flash_success(
                back,
                format!("Version \"{}\" imported; indexing files…", version.name),
            )
        }
        Err(error) => flash_error(back, error),
    }
}

#[post("/admin/versions/<id>/rescan")]
pub async fn rescan_version(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    let version = library::get_version(&state.pool, id).await?;
    library::mark_manifest_pending(&state.pool, id).await?;
    state.manifests.enqueue(id);
    flash_success(
        uri!(game_page(id = &version.game_id)).to_string(),
        format!("Re-indexing \"{}\"…", version.name),
    )
}

#[post("/admin/versions/<id>/delete")]
pub async fn delete_version(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    let version = library::get_version(&state.pool, id).await?;
    library::delete_version(&state.pool, id).await?;
    flash_success(
        uri!(game_page(id = &version.game_id)).to_string(),
        format!(
            "Removed \"{}\" from Ferric (files on disk are untouched).",
            version.name
        ),
    )
}

// ------------------------------------------------------ users & invites

#[derive(FromForm)]
pub struct InviteForm {
    is_admin: bool,
}

#[post("/admin/invites", data = "<form>")]
pub async fn create_invite(
    state: &State<AppState>,
    admin: AdminUser,
    form: Form<InviteForm>,
) -> FormResult {
    let token = auth::create_invite(
        &state.pool,
        Some(&admin.id),
        form.is_admin,
        state.config.auth.invite_ttl_days,
    )
    .await?;
    let url = auth::invite_url(&state.config.server.public_url, &token);
    flash_success("/admin", format!("Invite link (shown once): {url}"))
}

#[post("/admin/invites/<id>/delete")]
pub async fn delete_invite(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    auth::delete_invite(&state.pool, id).await?;
    flash_success("/admin", "Invite deleted.")
}

#[post("/admin/users/<id>/disable")]
pub async fn disable_user(state: &State<AppState>, admin: AdminUser, id: &str) -> FormResult {
    if id == admin.id {
        return flash_error(
            "/admin",
            crate::error::Error::bad_request("You can't disable yourself."),
        );
    }
    auth::set_disabled(&state.pool, id, true).await?;
    flash_success("/admin", "User disabled and signed out everywhere.")
}

#[post("/admin/users/<id>/enable")]
pub async fn enable_user(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    auth::set_disabled(&state.pool, id, false).await?;
    flash_success("/admin", "User enabled.")
}
