//! Images (cover art, banners) stored under `<data_dir>/assets`.
//!
//! Files are named by the SHA-256 of their contents, so a name never changes
//! meaning and can be cached forever. Types are decided by magic bytes, never
//! by what the uploader or remote server claims.

use std::path::PathBuf;

use rocket::fs::NamedFile;
use rocket::http::{Header, Status};
use rocket::request::{FromRequest, Outcome, Request};
use rocket::{get, routes, Responder, Route, State};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

use crate::auth::CurrentUser;
use crate::clients::api::ClientAuth;
use crate::config::Config;
use crate::error::{Error, Result};
use crate::state::AppState;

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

/// Validate and store an image; returns its asset name.
pub async fn store_image(config: &Config, bytes: &[u8]) -> Result<String> {
    if bytes.is_empty() {
        return Err(Error::bad_request("the image is empty"));
    }
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(Error::bad_request("images must be 10 MiB or smaller"));
    }
    let ext = sniff_extension(bytes)
        .ok_or_else(|| Error::bad_request("images must be PNG, JPEG or WebP"))?;
    let name = format!("{}.{ext}", hex::encode(Sha256::digest(bytes)));

    let dir = config.assets_dir();
    tokio::fs::create_dir_all(&dir).await?;
    let path = dir.join(&name);
    if tokio::fs::try_exists(&path).await? {
        return Ok(name); // identical content already stored
    }
    // Write then rename so readers never see a half-written file.
    let temp = dir.join(format!(".{name}.{}.tmp", crate::util::short_suffix()));
    tokio::fs::write(&temp, bytes).await?;
    tokio::fs::rename(&temp, &path).await?;
    Ok(name)
}

/// Delete an asset file once no game references it.
pub async fn remove_if_unused(pool: &SqlitePool, config: &Config, name: &str) -> Result<()> {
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
        match tokio::fs::remove_file(config.assets_dir().join(name)).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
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

#[derive(Responder)]
pub struct AssetFile {
    file: NamedFile,
    cache: Header<'static>,
}

#[get("/assets/<name>")]
pub async fn serve(state: &State<AppState>, _viewer: Viewer, name: &str) -> Result<AssetFile> {
    if !is_valid_name(name) {
        return Err(Error::NotFound);
    }
    let path: PathBuf = state.config.assets_dir().join(name);
    let file = NamedFile::open(path).await.map_err(|_| Error::NotFound)?;
    Ok(AssetFile {
        file,
        // Content-addressed: the bytes behind a name never change.
        cache: Header::new("Cache-Control", "private, max-age=31536000, immutable"),
    })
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
