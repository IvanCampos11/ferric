//! Cloud save endpoints for desktop clients, under `/api/v1/client`.
//! See `docs/client-api.md` ("Cloud saves").

use rocket::data::{Data, ToByteUnit};
use rocket::http::{ContentType, Status};
use rocket::outcome::Outcome;
use rocket::request::{self, FromRequest, Request};
use rocket::response::status::Created;
use rocket::response::{self, Responder, Response};
use rocket::serde::json::Json;
use rocket::{delete, get, post, put, routes, Route, State};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

use super::chunked::{self, Busy, Finisher, NewSession, SessionStatus};
use super::{NewSnapshot, Snapshot, Stored};
use crate::clients::api::{visible_game, ClientAuth};
use crate::error::{Error, Result};
use crate::library::Platform;
use crate::state::AppState;
use crate::storage::SizedReader;

pub fn routes() -> Vec<Route> {
    routes![
        list,
        upload,
        download,
        delete_all,
        create_upload,
        upload_status,
        put_chunk,
        finish_upload,
        cancel_upload
    ]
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

/// The `Range` header of a download, if any.
pub struct RangeHeader(Option<String>);

#[rocket::async_trait]
impl<'r> FromRequest<'r> for RangeHeader {
    type Error = ();

    async fn from_request(request: &'r Request<'_>) -> request::Outcome<Self, ()> {
        Outcome::Success(RangeHeader(
            request.headers().get_one("Range").map(str::to_string),
        ))
    }
}

/// What to send for a `Range` header on an object of `total` bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByteRange {
    /// No (usable) range: the whole object.
    Full,
    /// Bytes `start..end` (end exclusive).
    Part { start: u64, end: u64 },
    /// The range starts past the end.
    Unsatisfiable,
}

/// Single ranges only (`bytes=a-b`, `bytes=a-`, `bytes=-n`); anything else
/// is ignored and the whole object sent, as RFC 9110 allows.
pub fn parse_range(header: Option<&str>, total: u64) -> ByteRange {
    let Some(spec) = header.and_then(|h| h.trim().strip_prefix("bytes=")) else {
        return ByteRange::Full;
    };
    if spec.contains(',') {
        return ByteRange::Full;
    }
    let Some((first, last)) = spec.trim().split_once('-') else {
        return ByteRange::Full;
    };
    let (first, last) = (first.trim(), last.trim());
    let parsed = |text: &str| text.parse::<u64>().ok();
    let (start, end) = match (first.is_empty(), last.is_empty()) {
        // bytes=-n: the last n bytes.
        (true, false) => match parsed(last) {
            Some(0) => return ByteRange::Unsatisfiable,
            Some(n) => (total.saturating_sub(n), total),
            None => return ByteRange::Full,
        },
        (false, true) => match parsed(first) {
            Some(start) => (start, total),
            None => return ByteRange::Full,
        },
        (false, false) => match (parsed(first), parsed(last)) {
            (Some(start), Some(last)) if last >= start => {
                (start, last.saturating_add(1).min(total))
            }
            _ => return ByteRange::Full,
        },
        (true, true) => return ByteRange::Full,
    };
    if start >= total {
        return ByteRange::Unsatisfiable;
    }
    if start == 0 && end == total {
        return ByteRange::Full;
    }
    ByteRange::Part { start, end }
}

/// A snapshot's zip (or the requested part of it), streamed from its store
/// with an exact length.
pub struct SaveFile {
    /// `None` when the requested range can't be served.
    body: Option<SizedReader>,
    sha256: String,
    total: u64,
    range: ByteRange,
}

impl<'r> Responder<'r, 'static> for SaveFile {
    fn respond_to(self, _: &'r Request<'_>) -> response::Result<'static> {
        let mut response = Response::build();
        response
            .raw_header("X-Ferric-Save-Sha256", self.sha256)
            .raw_header("Cache-Control", "private, no-store")
            .raw_header("Accept-Ranges", "bytes");
        let Some(body) = self.body else {
            return response
                .status(Status::RangeNotSatisfiable)
                .raw_header("Content-Range", format!("bytes */{}", self.total))
                .ok();
        };
        if let ByteRange::Part { start, end } = self.range {
            response.status(Status::PartialContent).raw_header(
                "Content-Range",
                format!("bytes {start}-{}/{}", end - 1, self.total),
            );
        }
        let length = body.len();
        response
            .header(ContentType::ZIP)
            .sized_body(usize::try_from(length).ok(), body)
            .max_chunk_size(1024 * 1024)
            .ok()
    }
}

/// Open a snapshot for downloading, honouring a `Range` header so an
/// interrupted download of a large snapshot can resume.
pub async fn open_snapshot(
    state: &AppState,
    snapshot: &Snapshot,
    range: &RangeHeader,
) -> Result<SaveFile> {
    let total = snapshot.size.max(0) as u64;
    let range = parse_range(range.0.as_deref(), total);
    let body = match range {
        ByteRange::Full => Some(super::open(&state.stores, snapshot).await?),
        ByteRange::Part { start, end } => {
            Some(super::open_range(&state.stores, snapshot, start, end).await?)
        }
        ByteRange::Unsatisfiable => None,
    };
    Ok(SaveFile {
        body,
        sha256: snapshot.sha256.clone(),
        total,
        range,
    })
}

#[get("/saves/<id>")]
pub async fn download(
    state: &State<AppState>,
    auth: ClientAuth,
    range: RangeHeader,
    id: &str,
) -> Result<SaveFile> {
    ensure_enabled(state)?;
    let snapshot = super::get(&state.pool, &auth.user.id, id).await?;
    open_snapshot(state, &snapshot, &range).await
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

// ------------------------------------------------------ chunked uploads

#[derive(Deserialize)]
pub struct NewUploadRequest {
    platform: String,
    /// The snapshot this device last synced; omit if it never synced.
    #[serde(default)]
    parent: Option<String>,
    #[serde(default)]
    force: bool,
    /// Size of the whole zip in bytes.
    size: u64,
    /// Hex SHA-256 of the whole zip.
    sha256: String,
}

/// Start a resumable upload of a snapshot that is then sent in pieces
/// (`PUT /save-uploads/{id}?offset=`) and finished
/// (`POST /save-uploads/{id}/finish`).
#[post("/games/<game_id>/save-uploads", data = "<body>")]
pub async fn create_upload(
    state: &State<AppState>,
    auth: ClientAuth,
    game_id: &str,
    body: Json<NewUploadRequest>,
) -> Result<Created<Json<SessionStatus>>> {
    ensure_enabled(state)?;
    let game = visible_game(state, game_id).await?;
    let platform = Platform::parse(&body.platform)
        .ok_or_else(|| Error::bad_request("platform must be windows, linux or macos"))?;
    let session = chunked::create(
        state,
        NewSession {
            user_id: &auth.user.id,
            client_id: &auth.client.id,
            game_id: &game.id,
            platform,
            parent_id: body.parent.as_deref().filter(|id| !id.is_empty()),
            force: body.force,
            size: body.size,
            sha256: &body.sha256,
        },
    )
    .await?;
    let location = format!("/api/v1/client/save-uploads/{}", session.id);
    Ok(Created::new(location).body(Json(SessionStatus::from(session))))
}

/// Where an upload stands: `received` is the offset of the next piece.
#[get("/save-uploads/<id>")]
pub async fn upload_status(
    state: &State<AppState>,
    auth: ClientAuth,
    id: &str,
) -> Result<Json<SessionStatus>> {
    ensure_enabled(state)?;
    let session = chunked::get(&state.pool, &auth.user.id, &auth.client.id, id).await?;
    Ok(Json(session.into()))
}

/// `Content-Length` of a request, when it has one.
pub struct ContentLength(Option<u64>);

#[rocket::async_trait]
impl<'r> FromRequest<'r> for ContentLength {
    type Error = ();

    async fn from_request(request: &'r Request<'_>) -> request::Outcome<Self, ()> {
        Outcome::Success(ContentLength(
            request
                .headers()
                .get_one("Content-Length")
                .and_then(|value| value.trim().parse().ok()),
        ))
    }
}

/// One piece of an upload, starting at `offset`, which must be exactly the
/// upload's `received`. Answers with the new status. A piece that arrives
/// incomplete is dropped, so sending it again is always safe.
#[put("/save-uploads/<id>?<offset>", data = "<body>")]
pub async fn put_chunk(
    state: &State<AppState>,
    auth: ClientAuth,
    length: ContentLength,
    id: &str,
    offset: Option<u64>,
    body: Data<'_>,
) -> Result<Json<SessionStatus>> {
    ensure_enabled(state)?;
    let session = chunked::get(&state.pool, &auth.user.id, &auth.client.id, id).await?;
    let offset = offset.ok_or_else(|| Error::bad_request("offset is required"))?;
    let _busy = Busy::claim(&session.id)?;
    // Fresh, now that no other piece is being written.
    let session = chunked::get(&state.pool, &auth.user.id, &auth.client.id, id).await?;
    let (size, received) = (session.size(), session.received());
    if offset != received {
        return Err(Error::Conflict(format!(
            "this upload has {received} bytes; send the piece that starts there"
        )));
    }
    if received >= size {
        return Err(Error::bad_request(
            "every byte has arrived; finish the upload",
        ));
    }
    let limit = chunked::CHUNK_SIZE.min(size - received);
    if length.0.is_some_and(|length| length > limit) {
        return Err(Error::bad_request(format!(
            "this piece can be at most {limit} bytes"
        )));
    }

    let path = chunked::part_path(&state.config, &session.id);
    let mut file = match tokio::fs::OpenOptions::new().write(true).open(&path).await {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            chunked::discard(&state.pool, &state.config, &session.id).await?;
            return Err(Error::NotFound);
        }
        Err(error) => return Err(error.into()),
    };
    // Drop whatever an earlier, interrupted piece left after `received`.
    file.set_len(received).await?;
    file.seek(std::io::SeekFrom::Start(received)).await?;
    let written = async {
        let mut writer = tokio::io::BufWriter::new(&mut file);
        let n = body.open(limit.bytes()).stream_to(&mut writer).await?;
        writer.flush().await?;
        Ok::<_, std::io::Error>(n)
    }
    .await;
    let n = match written {
        Ok(n) => n,
        Err(error) => {
            let _ = file.set_len(received).await;
            return Err(error.into());
        }
    };
    let problem = if !n.complete {
        Some(format!("this piece can be at most {limit} bytes"))
    } else if n.written == 0 {
        Some("the piece is empty".to_string())
    } else if length.0.is_some_and(|length| length != n.written) {
        Some("the piece arrived incomplete; send it again".to_string())
    } else {
        None
    };
    if let Some(problem) = problem {
        let _ = file.set_len(received).await;
        return Err(Error::bad_request(problem));
    }
    file.sync_data().await?;
    drop(file);
    let session =
        chunked::record_progress(&state.pool, &session.id, received, received + n.written).await?;
    Ok(Json(session.into()))
}

#[derive(Deserialize, Default)]
pub struct FinishRequest {
    /// Replace the cloud version even if the upload wasn't started with
    /// `force` (the player chose this device's saves after a conflict).
    #[serde(default)]
    force: bool,
}

/// Turn a complete upload into a snapshot. Answers like
/// `POST /games/{id}/saves`: `201` with the new snapshot, `200` if it's
/// identical to the cloud version, `409` on a conflict (the upload stays,
/// so it can be finished with `force` without sending it again).
#[post("/save-uploads/<id>/finish", data = "<body>")]
pub async fn finish_upload(
    state: &State<AppState>,
    auth: ClientAuth,
    id: &str,
    body: Option<Json<FinishRequest>>,
) -> Result<(Status, Json<Snapshot>)> {
    ensure_enabled(state)?;
    let session = chunked::get(&state.pool, &auth.user.id, &auth.client.id, id).await?;
    visible_game(state, &session.game_id).await?;
    let force = body.map(|body| body.force).unwrap_or_default();
    let stored = chunked::finish(
        state,
        &session,
        Finisher {
            client_id: &auth.client.id,
            device_name: &auth.client.name,
        },
        force,
    )
    .await?;
    Ok(match stored {
        Stored::Created(snapshot) => (Status::Created, Json(snapshot)),
        Stored::Unchanged(snapshot) => (Status::Ok, Json(snapshot)),
    })
}

/// Give up on an upload and delete what arrived.
#[delete("/save-uploads/<id>")]
pub async fn cancel_upload(state: &State<AppState>, auth: ClientAuth, id: &str) -> Result<Status> {
    ensure_enabled(state)?;
    let session = chunked::get(&state.pool, &auth.user.id, &auth.client.id, id).await?;
    let _busy = Busy::claim(&session.id)?;
    chunked::discard(&state.pool, &state.config, &session.id).await?;
    Ok(Status::NoContent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_single_byte_ranges() {
        let part = |start, end| ByteRange::Part { start, end };
        assert_eq!(parse_range(None, 10), ByteRange::Full);
        assert_eq!(parse_range(Some("bytes=4-"), 10), part(4, 10));
        assert_eq!(parse_range(Some("bytes=2-5"), 10), part(2, 6));
        assert_eq!(parse_range(Some("bytes=2-99"), 10), part(2, 10));
        assert_eq!(parse_range(Some("bytes=-3"), 10), part(7, 10));
        assert_eq!(parse_range(Some("bytes=-30"), 10), ByteRange::Full);
        assert_eq!(parse_range(Some("bytes=0-"), 10), ByteRange::Full);
        assert_eq!(parse_range(Some("bytes=10-"), 10), ByteRange::Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=-0"), 10), ByteRange::Unsatisfiable);
        // Ignored: not bytes, several ranges, nonsense.
        assert_eq!(parse_range(Some("items=1-2"), 10), ByteRange::Full);
        assert_eq!(parse_range(Some("bytes=1-2,4-5"), 10), ByteRange::Full);
        assert_eq!(parse_range(Some("bytes=5-2"), 10), ByteRange::Full);
        assert_eq!(parse_range(Some("bytes=a-"), 10), ByteRange::Full);
    }
}
