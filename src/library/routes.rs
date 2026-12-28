//! Player-facing pages: the library grid and a game's detail page.

use rocket::request::FlashMessage;
use rocket::{get, routes, Route, State};
use rocket_dyn_templates::{context, Template};
use serde::Serialize;

use crate::assets;
use crate::auth::CurrentUser;
use crate::error::{Error, Result};
use crate::state::AppState;
use crate::web::flash_view;

pub fn routes() -> Vec<Route> {
    routes![library_page, game_page]
}

#[get("/")]
pub async fn library_page(
    state: &State<AppState>,
    user: CurrentUser,
    flash: Option<FlashMessage<'_>>,
) -> Result<Template> {
    let playtime = super::playtime_by_game(&state.pool, &user.id).await?;
    let games: Vec<LibraryCard> = super::list_games(&state.pool, false)
        .await?
        .into_iter()
        .map(|item| LibraryCard {
            playtime: playtime
                .get(&item.game.id)
                .map(|p| p.total_seconds)
                .unwrap_or(0),
            cover_url: item.game.cover_image.as_deref().map(assets::url),
            item,
        })
        .collect();
    Ok(Template::render(
        "library",
        context! { title: "Library", user: &user.0, games, flash: flash_view(flash) },
    ))
}

#[derive(Serialize)]
struct LibraryCard {
    #[serde(flatten)]
    item: super::GameListItem,
    /// Seconds this user has played.
    playtime: i64,
    cover_url: Option<String>,
}

#[get("/games/<slug>")]
pub async fn game_page(
    state: &State<AppState>,
    user: CurrentUser,
    slug: &str,
    flash: Option<FlashMessage<'_>>,
) -> Result<Template> {
    let game = super::get_game_by_slug(&state.pool, slug).await?;
    if game.deleted_at.is_some() || (game.archived_at.is_some() && !user.is_admin) {
        return Err(Error::NotFound);
    }
    let versions: Vec<_> = super::list_versions(&state.pool, &game.id)
        .await?
        .into_iter()
        .filter(|version| version.is_available())
        .collect();
    let playtime = super::playtime_by_game(&state.pool, &user.id)
        .await?
        .remove(&game.id)
        .unwrap_or_default();
    let cloud_saves = if state.config.saves.enabled {
        crate::saves::list(&state.pool, &user.id, &game.id).await?
    } else {
        Vec::new()
    };
    Ok(Template::render(
        "game",
        context! {
            title: &game.title,
            user: &user.0,
            cover_url: game.cover_image.as_deref().map(assets::url),
            banner_url: game.banner_image.as_deref().map(assets::url),
            save_locations: game.save_locations(),
            game: &game,
            versions,
            playtime,
            cloud_saves,
            flash: flash_view(flash),
        },
    ))
}
