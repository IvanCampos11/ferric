//! Collection endpoints for desktop clients, under `/api/v1/client`.
//! See `docs/client-api.md` ("Collections and favourites").

use rocket::http::Status;
use rocket::serde::json::Json;
use rocket::{delete, get, put, routes, Route, State};
use serde::{Deserialize, Serialize};

use super::{Collection, MAX_COLLECTIONS, MAX_GAMES, MAX_NAME_CHARS};
use crate::clients::api::ClientAuth;
use crate::error::Result;
use crate::state::AppState;

pub fn routes() -> Vec<Route> {
    routes![list, save, remove, add_game, remove_game]
}

#[derive(Serialize)]
pub struct CollectionsResponse {
    collections: Vec<Collection>,
    limits: Limits,
}

#[derive(Serialize)]
pub struct Limits {
    max_collections: i64,
    max_games_per_collection: i64,
    max_name_length: usize,
}

#[get("/collections")]
pub async fn list(state: &State<AppState>, auth: ClientAuth) -> Result<Json<CollectionsResponse>> {
    Ok(Json(CollectionsResponse {
        collections: super::list(&state.pool, &auth.user.id).await?,
        limits: Limits {
            max_collections: MAX_COLLECTIONS,
            max_games_per_collection: MAX_GAMES,
            max_name_length: MAX_NAME_CHARS,
        },
    }))
}

#[derive(Deserialize)]
pub struct SaveRequest {
    name: String,
}

#[put("/collections/<id>", format = "json", data = "<body>")]
pub async fn save(
    state: &State<AppState>,
    auth: ClientAuth,
    id: &str,
    body: Json<SaveRequest>,
) -> Result<Json<Collection>> {
    Ok(Json(
        super::save(&state.pool, &auth.user.id, id, &body.name).await?,
    ))
}

#[delete("/collections/<id>")]
pub async fn remove(state: &State<AppState>, auth: ClientAuth, id: &str) -> Result<Status> {
    super::delete(&state.pool, &auth.user.id, id).await?;
    Ok(Status::NoContent)
}

#[put("/collections/<id>/games/<game_id>")]
pub async fn add_game(
    state: &State<AppState>,
    auth: ClientAuth,
    id: &str,
    game_id: &str,
) -> Result<Status> {
    super::add_game(&state.pool, &auth.user.id, id, game_id).await?;
    Ok(Status::NoContent)
}

#[delete("/collections/<id>/games/<game_id>")]
pub async fn remove_game(
    state: &State<AppState>,
    auth: ClientAuth,
    id: &str,
    game_id: &str,
) -> Result<Status> {
    super::remove_game(&state.pool, &auth.user.id, id, game_id).await?;
    Ok(Status::NoContent)
}
