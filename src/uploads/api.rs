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

use super::{MissingBlob, NewUpload, Upload};
use crate::clients::api::ClientAuth;
use crate::error::{Error, Result};
use crate::library::{self, content};
use crate::state::AppState;
use crate::util::new_id;

/// The JSON body of `POST /uploads` holds the whole manifest, so it can be
/// large (about 200 bytes per file).
const MAX_CREATE_BODY_MIB: u64 = 256;

pub fn routes() -> Vec<Route> {
    routes![targets, create, list, status, put_blob, finish, cancel]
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

// --------------------------------------------------------------- targets

#[derive(Serialize)]
pub struct TargetsResponse {
    /// How to build the manifest: chunk size (must match), and the sizes
    /// the server's indexer uses for packing small files.
    layout: LayoutDto,
    libraries: Vec<TargetLibrary>,
    games: Vec<TargetGame>,
}

#[derive(Serialize)]
pub struct LayoutDto {
    chunk_size: u64,
    pack_threshold: u64,
    pack_size: u64,
}

#[derive(Serialize)]
pub struct TargetLibrary {
    id: String,
    /// Store the library's game files go to.
    storage: String,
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
/// version names. Also how to build the manifest.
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
    let mut libraries = Vec::new();
    for library in &state.config.libraries {
        libraries.push(TargetLibrary {
            id: library.id.clone(),
            storage: state.stores.library(&library.id)?.id().to_string(),
        });
    }
    let layout = state.config.manifest_layout;
    Ok(Json(TargetsResponse {
        layout: LayoutDto {
            chunk_size: layout.chunk_size,
            pack_threshold: layout.pack_threshold,
            pack_size: layout.pack_size,
        },
        libraries,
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
    /// Store the version goes to.
    storage: String,
    total_size: i64,
    file_count: i64,
    /// Chunks and packs the version is made of.
    blob_count: i64,
    /// The ones the server doesn't have yet: send exactly these.
    missing: Vec<MissingBlob>,
    missing_bytes: i64,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    /// The upload is deleted if nothing arrives before this.
    #[serde(with = "time::serde::rfc3339")]
    expires_at: OffsetDateTime,
}

async fn response(state: &AppState, upload: Upload) -> Result<UploadResponse> {
    let missing = super::missing(&state.pool, &upload).await?;
    let blob_count = super::blob_count(&state.pool, &upload).await?;
    Ok(UploadResponse {
        missing_bytes: missing.iter().map(|blob| blob.size).sum(),
        missing,
        blob_count,
        expires_at: upload.expires_at(),
        id: upload.id,
        game_id: upload.game_id,
        library_id: upload.library_id,
        game_folder: upload.game_folder,
        version_name: upload.version_name,
        storage: upload.store,
        total_size: upload.total_size,
        file_count: upload.file_count,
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

/// One chunk or pack, named by its SHA-256. The body must be exactly its
/// bytes; it's checked before it's stored.
#[put("/uploads/<id>/blobs/<hash>", data = "<body>")]
pub async fn put_blob(
    state: &State<AppState>,
    _admin: AdminClient,
    id: &str,
    hash: &str,
    body: Data<'_>,
) -> Result<Status> {
    let upload = super::get(&state.pool, id).await?;
    if !content::is_hash(hash) {
        return Err(Error::bad_request(
            "blobs are named by their lowercase hex SHA-256",
        ));
    }
    let size = super::blob_size(&state.pool, &upload, hash)
        .await?
        .ok_or_else(|| Error::bad_request("this upload doesn't include that blob"))?;

    tokio::fs::create_dir_all(state.config.temp_dir()).await?;
    crate::util::ensure_free(
        &state.config.temp_dir(),
        size,
        state.config.server.min_free_mib,
    )?;
    let temp = state
        .config
        .temp_dir()
        .join(format!("blob-{}.tmp", new_id("t")));
    let written = body.open(size.bytes()).into_file(&temp).await;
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
            "this blob must be {size} bytes"
        )));
    }
    super::put_blob(state, &upload, hash, size, &temp).await?;
    Ok(Status::NoContent)
}

#[derive(Serialize)]
pub struct FinishResponse {
    game_id: String,
    version_id: String,
}

/// Record the version. It's downloadable as soon as this returns.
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
    super::delete_upload(&state.pool, &upload).await?;
    Ok(Status::NoContent)
}
