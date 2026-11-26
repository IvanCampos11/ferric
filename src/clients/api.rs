//! JSON API for desktop clients, under `/api/v1/client`.
//! See `docs/client-api.md` for the protocol.

use rocket::http::{ContentType, Status};
use rocket::outcome::Outcome;
use rocket::request::{self, FromRequest, Request};
use rocket::response::{self, Responder, Response};
use rocket::serde::json::Json;
use rocket::{get, post, routes, Route, State};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use time::OffsetDateTime;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeek, AsyncSeekExt, ReadBuf};

use super::{Client, PollOutcome, POLL_INTERVAL_SECONDS};
use crate::assets;
use crate::auth::User;
use crate::error::{Error, Result};
use crate::library::{self, manifest::Manifest, Game, SaveLocation, Version};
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
        version_delta,
        chunk,
        pack,
        playtime,
        playtime_summary,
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
    server: ServerFeatures,
}

/// What this server supports, so clients can hide what's switched off.
#[derive(Serialize)]
pub struct ServerFeatures {
    version: &'static str,
    cloud_saves: bool,
    max_save_snapshot_bytes: u64,
}

#[get("/me")]
pub fn me(state: &State<AppState>, auth: ClientAuth) -> Json<MeResponse> {
    Json(MeResponse {
        server: ServerFeatures {
            version: env!("CARGO_PKG_VERSION"),
            cloud_saves: state.config.saves.enabled,
            max_save_snapshot_bytes: state.config.saves.max_snapshot_bytes(),
        },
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
    channel: String,
    /// The version clients should install / update to for this
    /// platform and channel.
    is_current: bool,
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
            channel: version.channel,
            is_current: version.is_current,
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
    developers: Option<String>,
    publishers: Option<String>,
    genres: Option<String>,
    release_date: Option<String>,
    steam_app_id: Option<i64>,
    /// Server-relative URLs (`/assets/...`); fetch with the same bearer token.
    cover_url: Option<String>,
    banner_url: Option<String>,
    save_locations: Vec<SaveLocation>,
    /// The signed-in user's playtime for this game.
    playtime: library::Playtime,
    #[serde(with = "time::serde::rfc3339")]
    updated_at: OffsetDateTime,
    versions: Vec<VersionDto>,
}

async fn game_dto(
    state: &AppState,
    game: Game,
    playtime: &HashMap<String, library::Playtime>,
) -> Result<GameDto> {
    let versions = library::list_versions(&state.pool, &game.id)
        .await?
        .into_iter()
        .filter(Version::is_ready)
        .map(VersionDto::from)
        .collect();
    Ok(GameDto {
        playtime: playtime.get(&game.id).cloned().unwrap_or_default(),
        save_locations: game.save_locations(),
        cover_url: game.cover_image.as_deref().map(assets::url),
        banner_url: game.banner_image.as_deref().map(assets::url),
        id: game.id,
        slug: game.slug,
        title: game.title,
        description: game.description,
        developers: game.developers,
        publishers: game.publishers,
        genres: game.genres,
        release_date: game.release_date,
        steam_app_id: game.steam_app_id,
        updated_at: game.updated_at,
        versions,
    })
}

#[get("/library")]
pub async fn library_list(state: &State<AppState>, auth: ClientAuth) -> Result<Json<Vec<GameDto>>> {
    let playtime = library::playtime_by_game(&state.pool, &auth.user.id).await?;
    let mut games = Vec::new();
    for item in library::list_games(&state.pool, false).await? {
        let dto = game_dto(state, item.game, &playtime).await?;
        if !dto.versions.is_empty() {
            games.push(dto);
        }
    }
    Ok(Json(games))
}

/// A game visible to clients: exists and isn't archived.
pub(crate) async fn visible_game(state: &AppState, id: &str) -> Result<Game> {
    let game = library::get_game(&state.pool, id).await?;
    if game.archived_at.is_some() {
        return Err(Error::NotFound);
    }
    Ok(game)
}

#[get("/games/<id>")]
pub async fn game_detail(
    state: &State<AppState>,
    auth: ClientAuth,
    id: &str,
) -> Result<Json<GameDto>> {
    let game = visible_game(state, id).await?;
    let playtime = library::playtime_by_game(&state.pool, &auth.user.id).await?;
    Ok(Json(game_dto(state, game, &playtime).await?))
}

/// A ready version of a visible game, with its manifest.
async fn downloadable(
    state: &AppState,
    version_id: &str,
) -> Result<(Game, Version, Arc<Manifest>)> {
    let version = library::get_version(&state.pool, version_id).await?;
    if !version.is_ready() {
        return Err(Error::NotFound);
    }
    let game = visible_game(state, &version.game_id).await?;
    let manifest = library::load_manifest(&state.pool, &state.manifest_cache, version_id).await?;
    Ok((game, version, manifest))
}

#[derive(Serialize)]
pub struct ManifestResponse {
    version: VersionDto,
    manifest: Arc<Manifest>,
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

#[derive(Serialize)]
pub struct DeltaResponse {
    from: String,
    to: String,
    #[serde(flatten)]
    delta: library::manifest::Delta,
}

/// What to download to update an install from version `from` to `<id>`.
#[get("/versions/<id>/delta?<from>")]
pub async fn version_delta(
    state: &State<AppState>,
    _auth: ClientAuth,
    id: &str,
    from: &str,
) -> Result<Json<DeltaResponse>> {
    let (_, to_version, to_manifest) = downloadable(state, id).await?;
    let from_version = library::get_version(&state.pool, from).await?;
    if from_version.game_id != to_version.game_id {
        return Err(Error::bad_request(
            "both versions must belong to the same game",
        ));
    }
    let from_manifest = library::load_manifest(&state.pool, &state.manifest_cache, from).await?;
    Ok(Json(DeltaResponse {
        from: from_version.id,
        to: to_version.id,
        delta: library::manifest::delta(&from_manifest, &to_manifest),
    }))
}

/// How much of a chunk is read from disk and handed to hyper at once.
const CHUNK_STREAM_BUFFER: usize = 1024 * 1024;

/// One chunk of one file, streamed from disk with an exact Content-Length.
pub struct ChunkBody {
    reader: ChunkReader,
    sha256: String,
}

impl<'r> Responder<'r, 'static> for ChunkBody {
    fn respond_to(self, _: &'r Request<'_>) -> response::Result<'static> {
        let length = self.reader.length;
        Response::build()
            .header(ContentType::Binary)
            .raw_header("X-Ferric-Chunk-Sha256", self.sha256)
            .raw_header("X-Ferric-Chunk-Length", length.to_string())
            .raw_header("Cache-Control", "private, no-store")
            .sized_body(usize::try_from(length).ok(), self.reader)
            // Rocket streams bodies 4 KiB at a time by default, and each read
            // of a tokio File is a hop to the blocking pool: that capped a
            // single download at ~130 MiB/s even on loopback.
            .max_chunk_size(CHUNK_STREAM_BUFFER)
            .ok()
    }
}

/// Reads exactly `length` bytes from an already-positioned file.
///
/// Rocket's sized bodies must be seekable; this only supports the "where am
/// I / how long am I" seeks used to measure a body, and errors on anything
/// that would actually move, rather than pretending to.
pub struct ChunkReader {
    inner: tokio::io::Take<tokio::fs::File>,
    length: u64,
    position: u64,
    seek_target: u64,
}

impl ChunkReader {
    fn new(file: tokio::fs::File, length: u64) -> Self {
        Self {
            inner: file.take(length),
            length,
            position: 0,
            seek_target: 0,
        }
    }
}

impl AsyncRead for ChunkReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut self.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = result {
            self.position += (buf.filled().len() - before) as u64;
        }
        result
    }
}

impl AsyncSeek for ChunkReader {
    fn start_seek(mut self: Pin<&mut Self>, target: std::io::SeekFrom) -> std::io::Result<()> {
        let resolved = match target {
            std::io::SeekFrom::Start(offset) => Some(offset),
            std::io::SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            std::io::SeekFrom::End(delta) => self.length.checked_add_signed(delta),
        };
        match resolved {
            Some(offset) if offset == self.position || offset == self.length => {
                self.seek_target = offset;
                Ok(())
            }
            _ => Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "chunk bodies can't seek",
            )),
        }
    }

    fn poll_complete(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<u64>> {
        // Measuring seeks (to the end and back) don't move the real cursor.
        Poll::Ready(Ok(self.seek_target))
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
        reader: ChunkReader::new(file, length),
        sha256: entry.chunks[chunk_index].clone(),
    })
}

/// Several small files, concatenated. Packs are capped at
/// `Layout::pack_size` (16 MiB), so they're simply read into memory.
pub struct PackBody {
    bytes: Vec<u8>,
    sha256: String,
}

impl<'r> Responder<'r, 'static> for PackBody {
    fn respond_to(self, _: &'r Request<'_>) -> response::Result<'static> {
        let length = self.bytes.len();
        Response::build()
            .header(ContentType::Binary)
            .raw_header("X-Ferric-Pack-Sha256", self.sha256)
            .raw_header("Cache-Control", "private, no-store")
            .sized_body(length, std::io::Cursor::new(self.bytes))
            .max_chunk_size(CHUNK_STREAM_BUFFER)
            .ok()
    }
}

#[get("/versions/<id>/packs/<pack_index>")]
pub async fn pack(
    state: &State<AppState>,
    _auth: ClientAuth,
    id: &str,
    pack_index: usize,
) -> Result<PackBody> {
    let (game, version, manifest) = downloadable(state, id).await?;
    let pack = manifest.packs.get(pack_index).ok_or(Error::NotFound)?;
    let root = library::version_dir(&state.config, &game, &version.name)?;

    let mut members = Vec::with_capacity(pack.files.len());
    for &index in &pack.files {
        let entry = manifest
            .files
            .get(index)
            .ok_or_else(|| Error::Internal("pack lists a missing file".into()))?;
        let path = library::manifest::resolve(&root, &entry.path)
            .ok_or_else(|| Error::Internal("manifest contains an unsafe path".into()))?;
        members.push((path, entry.size));
    }
    let size = pack.size;
    let bytes = tokio::task::spawn_blocking(move || read_pack(&members, size))
        .await
        .map_err(|error| Error::Internal(error.to_string()))??;
    Ok(PackBody {
        bytes,
        sha256: pack.sha256.clone(),
    })
}

/// Concatenate a pack's files, refusing symlinks and files whose size
/// changed since the manifest was built.
fn read_pack(members: &[(std::path::PathBuf, u64)], size: u64) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
    for (path, expected) in members {
        let metadata = std::fs::symlink_metadata(path).map_err(|_| stale())?;
        if !metadata.is_file() || metadata.len() != *expected {
            return Err(stale());
        }
        let start = bytes.len();
        std::fs::File::open(path)?
            .take(*expected)
            .read_to_end(&mut bytes)?;
        if (bytes.len() - start) as u64 != *expected {
            return Err(stale());
        }
    }
    Ok(bytes)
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
    /// Random id for this session (a UUID is fine). Optional, but without it
    /// a retried report is counted twice.
    session_id: Option<String>,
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
        library::PlaySession {
            game_id: &body.game_id,
            started_at: body.started_at,
            duration_seconds: body.duration_seconds,
            client_session_id: body.session_id.as_deref(),
        },
    )
    .await?;
    Ok(Status::NoContent)
}

#[derive(Serialize)]
pub struct PlaytimeEntry {
    game_id: String,
    #[serde(flatten)]
    playtime: library::Playtime,
}

/// The signed-in user's playtime for every game they've played, most
/// recently played first.
#[get("/playtime")]
pub async fn playtime_summary(
    state: &State<AppState>,
    auth: ClientAuth,
) -> Result<Json<Vec<PlaytimeEntry>>> {
    let mut entries: Vec<PlaytimeEntry> = library::playtime_by_game(&state.pool, &auth.user.id)
        .await?
        .into_iter()
        .map(|(game_id, playtime)| PlaytimeEntry { game_id, playtime })
        .collect();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.playtime.last_played_at));
    Ok(Json(entries))
}
