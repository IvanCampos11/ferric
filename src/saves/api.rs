//! Cloud save endpoints for desktop clients, under `/api/v1/client`.
//! See `docs/client-api.md` ("Cloud saves").

use rocket::data::{Data, ToByteUnit};
use rocket::http::{ContentType, Status};
use rocket::outcome::Outcome;
use rocket::request::{self, FromRequest, Request};
use rocket::response::{self, Responder, Response};
use rocket::serde::json::Json;
use rocket::{delete, get, post, routes, Route, State};
use serde::Serialize;

use super::{NewSnapshot, Snapshot, Stored};
use crate::clients::api::{visible_game, ClientAuth};
use crate::error::{Error, Result};
use crate::library::Platform;
use crate::state::AppState;
use crate::storage::SizedReader;

pub fn routes() -> Vec<Route> {
    routes![list, upload, download, delete_all]
}

fn ensure_enabled(state: &AppState) -> Result<()> {
    if state.config.saves.enabled {
        Ok(())
    } else {
        Err(Error::NotFound)
    }
}

/// `X-Ferric-Save-Sha256` on snapshot uploads.
pub struct SaveHash(String);

#[rocket::async_trait]
impl<'r> FromRequest<'r> for SaveHash {
    type Error = ();

    async fn from_request(request: &'r Request<'_>) -> request::Outcome<Self, ()> {
        match request.headers().get_one("X-Ferric-Save-Sha256") {
            Some(hash) => Outcome::Success(SaveHash(hash.to_string())),
            None => Outcome::Error((Status::BadRequest, ())),
        }
    }
}

#[derive(Serialize)]
pub struct SavesResponse {
    /// The newest snapshot: what "the cloud" has. `null` if none yet.
    cloud: Option<Snapshot>,
    /// All kept snapshots, newest first (`cloud` is the first one).
    snapshots: Vec<Snapshot>,
    max_snapshot_bytes: u64,
    keep: u32,
}

#[get("/games/<game_id>/saves")]
pub async fn list(
    state: &State<AppState>,
    auth: ClientAuth,
    game_id: &str,
) -> Result<Json<SavesResponse>> {
    ensure_enabled(state)?;
    let game = visible_game(state, game_id).await?;
    let snapshots = super::list(&state.pool, &auth.user.id, &game.id).await?;
    Ok(Json(SavesResponse {
        cloud: snapshots.first().cloned(),
        snapshots,
        max_snapshot_bytes: state.config.saves.max_snapshot_bytes(),
        keep: state.config.saves.keep,
    }))
}

/// Upload a snapshot. `parent` is the snapshot id this device last synced
/// (omit it if it never synced); `force=true` replaces the cloud version
/// even if it changed since (the player chose "keep local").
#[post("/games/<game_id>/saves?<platform>&<parent>&<force>", data = "<body>")]
#[allow(clippy::too_many_arguments)]
pub async fn upload(
    state: &State<AppState>,
    auth: ClientAuth,
    hash: SaveHash,
    game_id: &str,
    platform: &str,
    parent: Option<&str>,
    force: Option<bool>,
    body: Data<'_>,
) -> Result<(Status, Json<Snapshot>)> {
    ensure_enabled(state)?;
    let game = visible_game(state, game_id).await?;
    let platform = Platform::parse(platform)
        .ok_or_else(|| Error::bad_request("platform must be windows, linux or macos"))?;
    let config = &state.config;

    tokio::fs::create_dir_all(config.temp_dir()).await?;
    crate::util::ensure_free(&config.temp_dir(), 0, config.server.min_free_mib)?;
    let temp = super::temp_path(config);
    let limit = config.saves.max_snapshot_bytes();
    let written = body.open(limit.bytes()).into_file(&temp).await;
    let complete = match written {
        Ok(file) => file.is_complete(),
        Err(error) => {
            let _ = tokio::fs::remove_file(&temp).await;
            return Err(error.into());
        }
    };
    if !complete {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(Error::bad_request(format!(
            "save snapshots can be at most {} MiB on this server",
            config.saves.max_snapshot_mib
        )));
    }

    let stored = super::store(
        &state.pool,
        config,
        &state.stores,
        &temp,
        NewSnapshot {
            user_id: &auth.user.id,
            client_id: Some(&auth.client.id),
            device_name: &auth.client.name,
            game_id: &game.id,
            platform,
            parent_id: parent.filter(|id| !id.is_empty()),
            force: force.unwrap_or(false),
            sha256: &hash.0,
        },
    )
    .await?;
    Ok(match stored {
        Stored::Created(snapshot) => (Status::Created, Json(snapshot)),
        Stored::Unchanged(snapshot) => (Status::Ok, Json(snapshot)),
    })
}

/// A snapshot's zip, streamed from its store with an exact length.
pub struct SaveFile {
    body: SizedReader,
    sha256: String,
}

impl<'r> Responder<'r, 'static> for SaveFile {
    fn respond_to(self, _: &'r Request<'_>) -> response::Result<'static> {
        let length = self.body.len();
        Response::build()
            .header(ContentType::ZIP)
            .raw_header("X-Ferric-Save-Sha256", self.sha256)
            .raw_header("Cache-Control", "private, no-store")
            .sized_body(usize::try_from(length).ok(), self.body)
            .max_chunk_size(1024 * 1024)
            .ok()
    }
}

pub async fn open_snapshot(state: &AppState, snapshot: &Snapshot) -> Result<SaveFile> {
    Ok(SaveFile {
        body: super::open(&state.stores, snapshot).await?,
        sha256: snapshot.sha256.clone(),
    })
}

#[get("/saves/<id>")]
pub async fn download(state: &State<AppState>, auth: ClientAuth, id: &str) -> Result<SaveFile> {
    ensure_enabled(state)?;
    let snapshot = super::get(&state.pool, &auth.user.id, id).await?;
    open_snapshot(state, &snapshot).await
}

/// Delete all of the player's cloud saves for a game.
#[delete("/games/<game_id>/saves")]
pub async fn delete_all(
    state: &State<AppState>,
    auth: ClientAuth,
    game_id: &str,
) -> Result<Status> {
    ensure_enabled(state)?;
    super::delete_all(&state.pool, &state.stores, &auth.user.id, game_id).await?;
    Ok(Status::NoContent)
}
