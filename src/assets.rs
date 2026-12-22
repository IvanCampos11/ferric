//! Images (cover art, banners), kept as `assets/<sha256>.<ext>` in the
//! `[artwork]` store (the data directory by default, or any S3 bucket).
//!
//! Files are named by the SHA-256 of their contents, so a name never changes
//! meaning and can be cached forever. Types are decided by magic bytes, never
//! by what the uploader or remote server claims.

use bytes::Bytes;
use rocket::http::{ContentType, Status};
use rocket::request::{FromRequest, Outcome, Request};
use rocket::response::{self, Responder, Response};
use rocket::{get, routes, Route, State};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use tokio::io::AsyncReadExt;

use crate::auth::CurrentUser;
use crate::clients::api::ClientAuth;
use crate::error::{Error, Result};
use crate::state::AppState;
use crate::storage::{SizedReader, Stores};

pub const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;

pub fn routes() -> Vec<Route> {
    routes![serve]
}

/// Detect a supported image type from its first bytes.
pub fn sniff_extension(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

/// `<64 hex>.<png|jpg|webp>`, nothing else.
pub fn is_valid_name(name: &str) -> bool {
    let Some((hash, ext)) = name.split_once('.') else {
        return false;
    };
    hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && matches!(ext, "png" | "jpg" | "webp")
}

fn key(name: &str) -> String {
    format!("assets/{name}")
}

/// Validate and store an image; returns its asset name.
pub async fn store_image(stores: &Stores, bytes: &[u8]) -> Result<String> {
    if bytes.is_empty() {
        return Err(Error::bad_request("the image is empty"));
    }
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(Error::bad_request("images must be 10 MiB or smaller"));
    }
    let ext = sniff_extension(bytes)
        .ok_or_else(|| Error::bad_request("images must be PNG, JPEG or WebP"))?;
    let name = format!("{}.{ext}", hex::encode(Sha256::digest(bytes)));
    let store = stores.artwork();
    if !store.exists(&key(&name)).await? {
        store
            .put_bytes(&key(&name), Bytes::copy_from_slice(bytes))
            .await?;
    }
    Ok(name)
}

/// Delete an asset from every store once no game references it.
pub async fn remove_if_unused(pool: &SqlitePool, stores: &Stores, name: &str) -> Result<()> {
    if !is_valid_name(name) {
        return Ok(());
    }
    let users: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM games WHERE cover_image = ?1 OR banner_image = ?1",
    )
    .bind(name)
    .fetch_one(pool)
    .await?;
    if users == 0 {
        for store in stores.all() {
            store.delete(&key(name)).await?;
        }
    }
    Ok(())
}

/// Find an asset: the `[artwork]` store first, then any other store (where
/// it may still be from before a config change).
pub async fn open(stores: &Stores, name: &str) -> Result<Option<SizedReader>> {
    for store in stores.artwork_search_order() {
        if let Some(reader) = store.get(&key(name)).await? {
            return Ok(Some(reader));
        }
    }
    Ok(None)
}

/// Outcome of [`migrate`].
#[derive(Debug, Default)]
pub struct Migrated {
    pub moved: usize,
    pub failed: usize,
}

/// Move every artwork file in use into the `[artwork]` store, checking the
/// original against its name (which is its SHA-256) and reading the copy
/// back from the target before deleting the original.
pub async fn migrate(pool: &SqlitePool, stores: &Stores) -> Result<Migrated> {
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT cover_image FROM games WHERE cover_image IS NOT NULL
         UNION SELECT banner_image FROM games WHERE banner_image IS NOT NULL",
    )
    .fetch_all(pool)
    .await?;
    let target = stores.artwork();
    let mut report = Migrated::default();
    for name in names.iter().filter(|name| is_valid_name(name)) {
        if target.exists(&key(name)).await? {
            continue;
        }
        let mut found = false;
        for source in stores
            .all()
            .into_iter()
            .filter(|store| store.id() != target.id())
        {
            let Some(mut reader) = source.get(&key(name)).await? else {
                continue;
            };
            found = true;
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes).await?;
            let hash = name.split('.').next().unwrap_or_default();
            if hash != hex::encode(Sha256::digest(&bytes)) {
                tracing::error!(%name, storage = %source.id(), "artwork doesn't match its hash; left where it is");
                report.failed += 1;
                break;
            }
            target.put_bytes(&key(name), Bytes::from(bytes)).await?;
            if let Err(error) = crate::storage::verify_copy(&target, &key(name), hash).await {
                tracing::error!(%name, storage = %target.id(), %error, "artwork copy didn't check out; original kept");
                report.failed += 1;
                break;
            }
            source.delete(&key(name)).await?;
            report.moved += 1;
            break;
        }
        if !found {
            tracing::warn!(%name, "artwork is referenced but missing from every store");
            report.failed += 1;
        }
    }
    Ok(report)
}

pub fn url(name: &str) -> String {
    format!("/assets/{name}")
}

/// Anyone allowed to see the library: a signed-in browser or a paired client.
pub struct Viewer;

#[rocket::async_trait]
impl<'r> FromRequest<'r> for Viewer {
    type Error = ();

    async fn from_request(request: &'r Request<'_>) -> Outcome<Self, ()> {
        if request.guard::<CurrentUser>().await.is_success()
            || request.guard::<ClientAuth>().await.is_success()
        {
            Outcome::Success(Viewer)
        } else {
            Outcome::Error((Status::Unauthorized, ()))
        }
    }
}

/// An image streamed from its store; immutable, so cacheable forever.
pub struct AssetFile {
    body: SizedReader,
    content_type: ContentType,
}

impl<'r> Responder<'r, 'static> for AssetFile {
    fn respond_to(self, _: &'r Request<'_>) -> response::Result<'static> {
        let length = self.body.len();
        Response::build()
            .header(self.content_type)
            // Content-addressed: the bytes behind a name never change.
            .raw_header("Cache-Control", "private, max-age=31536000, immutable")
            .sized_body(usize::try_from(length).ok(), self.body)
            .ok()
    }
}

#[get("/assets/<name>")]
pub async fn serve(state: &State<AppState>, _viewer: Viewer, name: &str) -> Result<AssetFile> {
    if !is_valid_name(name) {
        return Err(Error::NotFound);
    }
    let content_type = match name.rsplit('.').next() {
        Some("png") => ContentType::PNG,
        Some("jpg") => ContentType::JPEG,
        Some("webp") => ContentType::WEBP,
        _ => return Err(Error::NotFound),
    };
    let body = open(&state.stores, name).await?.ok_or(Error::NotFound)?;
    Ok(AssetFile { body, content_type })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_types_by_magic_bytes() {
        assert_eq!(sniff_extension(b"\x89PNG\r\n\x1a\nrest"), Some("png"));
        assert_eq!(sniff_extension(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("jpg"));
        assert_eq!(sniff_extension(b"RIFF\0\0\0\0WEBPVP8 "), Some("webp"));
        assert_eq!(sniff_extension(b"<svg onload=alert(1)>"), None);
        assert_eq!(sniff_extension(b""), None);
    }

    #[test]
    fn validates_names() {
        let hash = "a".repeat(64);
        assert!(is_valid_name(&format!("{hash}.png")));
        assert!(!is_valid_name(&format!("{hash}.svg")));
        assert!(!is_valid_name("../../etc/passwd"));
        assert!(!is_valid_name(&format!("{}.png", "A".repeat(64))));
    }
}
