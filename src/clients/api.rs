//! JSON API for desktop clients, under `/api/v1/client`.
//! See `docs/client-api.md` for the protocol.

use rocket::http::{ContentType, Status};
use rocket::outcome::Outcome;
use rocket::request::{self, FromRequest, Request};
use rocket::response::{self, Responder, Response};
use rocket::serde::json::Json;
use rocket::{get, post, routes, Route, State};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use super::{Client, PollOutcome, POLL_INTERVAL_SECONDS};
use crate::auth::User;
use crate::error::{Error, Result};
use crate::library::{self, manifest::Manifest, Game, Version};
use crate::rate_limit::ClientIp;
use crate::state::AppState;
use crate::util::format_user_code;

pub fn routes() -> Vec<Route> {
    routes![
        pair_start,
        pair_poll,
        me,
        sign_out,
        library_list,
        game_detail,
        version_manifest,
        chunk,
        playtime,
    ]
}

// --------------------------------------------------------------- guard

/// An authenticated desktop client (`Authorization: Bearer <client token>`).
pub struct ClientAuth {
    pub client: Client,
    pub user: User,
}

#[rocket::async_trait]
impl<'r> FromRequest<'r> for ClientAuth {
    type Error = ();

    async fn from_request(request: &'r Request<'_>) -> request::Outcome<Self, ()> {
        let Some(state) = request.rocket().state::<AppState>() else {
            return Outcome::Error((Status::InternalServerError, ()));
        };
        let Some(token) = request
            .headers()
            .get_one("Authorization")
            .and_then(|value| value.strip_prefix("Bearer "))
        else {
            return Outcome::Error((Status::Unauthorized, ()));
        };
        match super::authenticate(&state.pool, token.trim()).await {
            Ok(Some((client, user))) => Outcome::Success(ClientAuth { client, user }),
            Ok(None) => Outcome::Error((Status::Unauthorized, ())),
            Err(error) => {
                tracing::error!(%error, "client authentication failed");
                Outcome::Error((Status::InternalServerError, ()))
            }
        }
    }
}

// ------------------------------------------------------------- pairing

#[derive(Deserialize)]
pub struct PairStartRequest {
    name: String,
    platform: String,
}

#[derive(Serialize)]
pub struct PairStartResponse {
    user_code: String,
    poll_token: String,
    verification_url: String,
    verification_url_complete: String,
    #[serde(with = "time::serde::rfc3339")]
    expires_at: OffsetDateTime,
    poll_interval_seconds: u64,
}

#[post("/pair/start", format = "json", data = "<body>")]
pub async fn pair_start(
    state: &State<AppState>,
    ip: ClientIp,
    body: Json<PairStartRequest>,
) -> Result<Json<PairStartResponse>> {
    state.limits.client_start.check(&ip.0)?;
    let started = super::start_pairing(&state.pool, &body.name, &body.platform).await?;
    let base = &state.config.server.public_url;
    let user_code = format_user_code(&started.user_code);
    Ok(Json(PairStartResponse {
        verification_url: format!("{base}/device"),
        verification_url_complete: format!("{base}/device?code={user_code}"),
        user_code,
        poll_token: started.poll_token,
        expires_at: started.expires_at,
        poll_interval_seconds: POLL_INTERVAL_SECONDS,
    }))
}

#[derive(Deserialize)]
pub struct PairPollRequest {
    poll_token: String,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PairPollResponse {
    Pending,
    Approved { client_id: String, token: String },
}

#[post("/pair/poll", format = "json", data = "<body>")]
pub async fn pair_poll(
    state: &State<AppState>,
    body: Json<PairPollRequest>,
) -> Result<Json<PairPollResponse>> {
    Ok(Json(
        match super::poll_pairing(&state.pool, &body.poll_token).await? {
            PollOutcome::Pending => PairPollResponse::Pending,
            PollOutcome::Approved { client_id, token } => {
                PairPollResponse::Approved { client_id, token }
            }
        },
    ))
}

// ------------------------------------------------------------- account

#[derive(Serialize)]
pub struct UserDto {
    id: String,
    username: String,
    display_name: String,
    is_admin: bool,
}

#[derive(Serialize)]
pub struct MeResponse {
    client: Client,
    user: UserDto,
}

#[get("/me")]
pub fn me(auth: ClientAuth) -> Json<MeResponse> {
    Json(MeResponse {
        client: auth.client,
        user: UserDto {
            id: auth.user.id,
            username: auth.user.username,
            display_name: auth.user.display_name,
            is_admin: auth.user.is_admin,
        },
    })
}

/// Client signs itself out (revokes its own token).
#[post("/sign-out")]
pub async fn sign_out(state: &State<AppState>, auth: ClientAuth) -> Result<Status> {
    super::revoke(&state.pool, &auth.client.id, &auth.user.id).await?;
    Ok(Status::NoContent)
}

// ------------------------------------------------------------- library

#[derive(Serialize)]
pub struct VersionDto {
    id: String,
    name: String,
    platform: String,
    launch_command: String,
    setup_command: Option<String>,
    total_size: Option<i64>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
}

impl From<Version> for VersionDto {
    fn from(version: Version) -> Self {
        Self {
            id: version.id,
            name: version.name,
            platform: version.platform,
            launch_command: version.launch_command,
            setup_command: version.setup_command,
            total_size: version.total_size,
            created_at: version.created_at,
        }
    }
}

#[derive(Serialize)]
pub struct GameDto {
    id: String,
    slug: String,
    title: String,
    description: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    updated_at: OffsetDateTime,
    versions: Vec<VersionDto>,
}

async fn game_dto(state: &AppState, game: Game) -> Result<GameDto> {
    let versions = library::list_versions(&state.pool, &game.id)
        .await?
        .into_iter()
        .filter(Version::is_ready)
        .map(VersionDto::from)
        .collect();
    Ok(GameDto {
        id: game.id,
        slug: game.slug,
        title: game.title,
        description: game.description,
        updated_at: game.updated_at,
        versions,
    })
}

#[get("/library")]
pub async fn library_list(
    state: &State<AppState>,
    _auth: ClientAuth,
) -> Result<Json<Vec<GameDto>>> {
    let mut games = Vec::new();
    for item in library::list_games(&state.pool, false).await? {
        let dto = game_dto(state, item.game).await?;
        if !dto.versions.is_empty() {
            games.push(dto);
        }
    }
    Ok(Json(games))
}

/// A game visible to clients: exists and isn't archived.
async fn visible_game(state: &AppState, id: &str) -> Result<Game> {
    let game = library::get_game(&state.pool, id).await?;
    if game.archived_at.is_some() {
        return Err(Error::NotFound);
    }
    Ok(game)
}

#[get("/games/<id>")]
pub async fn game_detail(
    state: &State<AppState>,
    _auth: ClientAuth,
    id: &str,
) -> Result<Json<GameDto>> {
    let game = visible_game(state, id).await?;
    Ok(Json(game_dto(state, game).await?))
}

/// A ready version of a visible game, with its manifest.
async fn downloadable(state: &AppState, version_id: &str) -> Result<(Game, Version, Manifest)> {
    let version = library::get_version(&state.pool, version_id).await?;
    if !version.is_ready() {
        return Err(Error::NotFound);
    }
    let game = visible_game(state, &version.game_id).await?;
    let manifest = library::load_manifest(&state.pool, version_id).await?;
    Ok((game, version, manifest))
}

#[derive(Serialize)]
pub struct ManifestResponse {
    version: VersionDto,
    manifest: Manifest,
}

#[get("/versions/<id>/manifest")]
pub async fn version_manifest(
    state: &State<AppState>,
    _auth: ClientAuth,
    id: &str,
) -> Result<Json<ManifestResponse>> {
    let (_, version, manifest) = downloadable(state, id).await?;
    Ok(Json(ManifestResponse {
        version: version.into(),
        manifest,
    }))
}

/// One chunk of one file, streamed from disk.
pub struct ChunkBody {
    file: tokio::io::Take<tokio::fs::File>,
    sha256: String,
    length: u64,
}

impl<'r> Responder<'r, 'static> for ChunkBody {
    fn respond_to(self, _: &'r Request<'_>) -> response::Result<'static> {
        Response::build()
            .header(ContentType::Binary)
            .raw_header("X-Ferric-Chunk-Sha256", self.sha256)
            .raw_header("X-Ferric-Chunk-Length", self.length.to_string())
            .raw_header("Cache-Control", "private, no-store")
            .streamed_body(self.file)
            .ok()
    }
}

#[get("/versions/<id>/files/<file_index>/chunks/<chunk_index>")]
pub async fn chunk(
    state: &State<AppState>,
    _auth: ClientAuth,
    id: &str,
    file_index: usize,
    chunk_index: usize,
) -> Result<ChunkBody> {
    let (game, version, manifest) = downloadable(state, id).await?;
    let entry = manifest.files.get(file_index).ok_or(Error::NotFound)?;
    let (offset, length) = entry
        .chunk_range(manifest.chunk_size, chunk_index)
        .ok_or(Error::NotFound)?;

    let root = library::version_dir(&state.config, &game, &version.name)?;
    let path = library::manifest::resolve(&root, &entry.path)
        .ok_or_else(|| Error::Internal("manifest contains an unsafe path".into()))?;

    // Refuse symlinks and files that changed since the manifest was built.
    let metadata = tokio::fs::symlink_metadata(&path)
        .await
        .map_err(|_| stale())?;
    if !metadata.is_file() || metadata.len() != entry.size {
        return Err(stale());
    }

    let mut file = tokio::fs::File::open(&path).await?;
    file.seek(std::io::SeekFrom::Start(offset)).await?;
    Ok(ChunkBody {
        file: file.take(length),
        sha256: entry.chunks[chunk_index].clone(),
        length,
    })
}

fn stale() -> Error {
    Error::Conflict("files changed on the server since this version was indexed".into())
}

// ------------------------------------------------------------ playtime

#[derive(Deserialize)]
pub struct PlaytimeRequest {
    game_id: String,
    #[serde(with = "time::serde::rfc3339")]
    started_at: OffsetDateTime,
    duration_seconds: i64,
}

#[post("/playtime", format = "json", data = "<body>")]
pub async fn playtime(
    state: &State<AppState>,
    auth: ClientAuth,
    body: Json<PlaytimeRequest>,
) -> Result<Status> {
    library::record_play_session(
        &state.pool,
        &auth.user.id,
        Some(&auth.client.id),
        &body.game_id,
        body.started_at,
        body.duration_seconds,
    )
    .await?;
    Ok(Status::NoContent)
}
