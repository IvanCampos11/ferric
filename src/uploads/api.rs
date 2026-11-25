//! Upload endpoints under `/api/v1/client/uploads`, for admins' desktop
//! clients. See `docs/client-api.md` ("Uploading").

use rocket::data::{Data, ToByteUnit};
use rocket::http::Status;
use rocket::outcome::Outcome;
use rocket::request::{self, FromRequest, Request};
use rocket::response::status::Created;
use rocket::serde::json::Json;
use rocket::{delete, get, post, put, routes, Route, State};
use serde::Serialize;
use time::OffsetDateTime;

use super::{NewUpload, Upload};
use crate::clients::api::ClientAuth;
use crate::error::{Error, Result};
use crate::library;
use crate::state::AppState;

/// The JSON body of `POST /uploads` lists every file, so it can be large.
const MAX_CREATE_BODY_MIB: u64 = 128;

pub fn routes() -> Vec<Route> {
    routes![targets, create, list, status, put_part, finish, cancel]
}

/// A paired client whose user is an admin.
pub struct AdminClient(pub ClientAuth);

#[rocket::async_trait]
impl<'r> FromRequest<'r> for AdminClient {
    type Error = ();

    async fn from_request(request: &'r Request<'_>) -> request::Outcome<Self, ()> {
        match ClientAuth::from_request(request).await {
            Outcome::Success(auth) if auth.user.is_admin => Outcome::Success(AdminClient(auth)),
            Outcome::Success(_) => Outcome::Error((Status::Forbidden, ())),
            Outcome::Error(error) => Outcome::Error(error),
            Outcome::Forward(status) => Outcome::Forward(status),
        }
    }
}

/// `X-Ferric-Part-Sha256` on part uploads.
pub struct PartHash(String);

#[rocket::async_trait]
impl<'r> FromRequest<'r> for PartHash {
    type Error = ();

    async fn from_request(request: &'r Request<'_>) -> request::Outcome<Self, ()> {
        match request.headers().get_one("X-Ferric-Part-Sha256") {
            Some(hash) => Outcome::Success(PartHash(hash.to_string())),
            None => Outcome::Error((Status::BadRequest, ())),
        }
    }
}

// --------------------------------------------------------------- targets

#[derive(Serialize)]
pub struct TargetsResponse {
    part_size: u64,
    libraries: Vec<String>,
    games: Vec<TargetGame>,
}

#[derive(Serialize)]
pub struct TargetGame {
    id: String,
    title: String,
    library_id: String,
    folder: String,
    archived: bool,
    versions: Vec<String>,
}

/// Where an upload can go: libraries for new games, and every game
/// (including archived ones and ones without versions) with its existing
/// version names.
#[get("/uploads/targets")]
pub async fn targets(
    state: &State<AppState>,
    _admin: AdminClient,
) -> Result<Json<TargetsResponse>> {
    let mut games = Vec::new();
    for item in library::list_games(&state.pool, true).await? {
        let game = item.game;
        let versions = library::list_versions(&state.pool, &game.id)
            .await?
            .into_iter()
            .map(|version| version.name)
            .collect();
        games.push(TargetGame {
            archived: game.archived_at.is_some(),
            id: game.id,
            title: game.title,
            library_id: game.library_id,
            folder: game.folder,
            versions,
        });
    }
    Ok(Json(TargetsResponse {
        part_size: state.config.upload_part_size,
        libraries: state
            .config
            .libraries
            .iter()
            .map(|library| library.id.clone())
            .collect(),
        games,
    }))
}

// --------------------------------------------------------------- uploads

#[derive(Serialize)]
pub struct UploadResponse {
    id: String,
    game_id: Option<String>,
    library_id: String,
    game_folder: String,
    version_name: String,
    total_size: u64,
    part_size: u64,
    part_count: u64,
    file_count: i64,
    /// Parts the server already has; send the others.
    received_parts: Vec<u64>,
    received_bytes: u64,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    /// The upload is deleted if no part arrives before this.
    #[serde(with = "time::serde::rfc3339")]
    expires_at: OffsetDateTime,
}

async fn response(state: &AppState, upload: Upload) -> Result<UploadResponse> {
    let received_parts = super::received_parts(&state.pool, &upload.id).await?;
    let received_bytes = received_parts
        .iter()
        .filter_map(|&part| upload.part_range(part))
        .map(|(_, len)| len)
        .sum();
    Ok(UploadResponse {
        total_size: upload.total_size(),
        part_size: upload.part_size(),
        part_count: upload.part_count(),
        expires_at: upload.expires_at(),
        id: upload.id,
        game_id: upload.game_id,
        library_id: upload.library_id,
        game_folder: upload.game_folder,
        version_name: upload.version_name,
        file_count: upload.file_count,
        received_parts,
        received_bytes,
        created_at: upload.created_at,
    })
}

#[post("/uploads", data = "<body>")]
pub async fn create(
    state: &State<AppState>,
    admin: AdminClient,
    body: Data<'_>,
) -> Result<Created<Json<UploadResponse>>> {
    let bytes = body
        .open(MAX_CREATE_BODY_MIB.mebibytes())
        .into_bytes()
        .await?;
    if !bytes.is_complete() {
        return Err(Error::bad_request(format!(
            "the upload description is larger than {MAX_CREATE_BODY_MIB} MiB"
        )));
    }
    let request: NewUpload = serde_json::from_slice(&bytes)
        .map_err(|error| Error::bad_request(format!("invalid upload description: {error}")))?;
    let AdminClient(auth) = admin;
    let upload = super::create(state, &auth.user, &auth.client.id, request).await?;
    let location = format!("/api/v1/client/uploads/{}", upload.id);
    Ok(Created::new(location).body(Json(response(state, upload).await?)))
}

/// Unfinished uploads (from any admin), oldest first.
#[get("/uploads")]
pub async fn list(
    state: &State<AppState>,
    _admin: AdminClient,
) -> Result<Json<Vec<UploadResponse>>> {
    let mut uploads = Vec::new();
    for item in super::list(&state.pool).await? {
        let upload = super::get(&state.pool, &item.id).await?;
        uploads.push(response(state, upload).await?);
    }
    Ok(Json(uploads))
}

#[get("/uploads/<id>", rank = 2)]
pub async fn status(
    state: &State<AppState>,
    _admin: AdminClient,
    id: &str,
) -> Result<Json<UploadResponse>> {
    let upload = super::get(&state.pool, id).await?;
    Ok(Json(response(state, upload).await?))
}

#[put("/uploads/<id>/parts/<part>", data = "<body>")]
pub async fn put_part(
    state: &State<AppState>,
    _admin: AdminClient,
    hash: PartHash,
    id: &str,
    part: u64,
    body: Data<'_>,
) -> Result<Status> {
    let upload = super::get(&state.pool, id).await?;
    let (_, len) = upload.part_range(part).ok_or(Error::NotFound)?;
    let bytes = body.open(len.bytes()).into_bytes().await?;
    if !bytes.is_complete() {
        return Err(Error::bad_request(format!(
            "part {part} must be exactly {len} bytes"
        )));
    }
    super::write_part(state, &upload, part, bytes.into_inner(), &hash.0).await?;
    Ok(Status::NoContent)
}

#[derive(Serialize)]
pub struct FinishResponse {
    game_id: String,
    version_id: String,
}

/// Move the files into the library and import the version. It is indexed in
/// the background; poll `GET /games/{game_id}` until it's listed.
#[post("/uploads/<id>/finish")]
pub async fn finish(
    state: &State<AppState>,
    _admin: AdminClient,
    id: &str,
) -> Result<Json<FinishResponse>> {
    let upload = super::get(&state.pool, id).await?;
    let finished = super::finish(state, &upload).await?;
    Ok(Json(FinishResponse {
        game_id: finished.game_id,
        version_id: finished.version_id,
    }))
}

#[delete("/uploads/<id>")]
pub async fn cancel(state: &State<AppState>, _admin: AdminClient, id: &str) -> Result<Status> {
    let upload = super::get(&state.pool, id).await?;
    super::delete_upload(state, &upload).await?;
    Ok(Status::NoContent)
}
