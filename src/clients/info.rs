//! `GET /api/v1/client/info`: what this server is and what it supports.
//!
//! Clients call this before pairing (it needs no token) and on start-up to
//! decide which features to show, and to tell the user to update when the
//! server and client can't talk to each other. New client-visible features
//! get a [`Capability`] so older clients and servers keep working together.

use rocket::serde::json::Json;
use rocket::{get, State};
use serde::Serialize;

use crate::config::Config;
use crate::state::AppState;

/// Version of the `/api/v1/client` protocol. Only bumped for changes that
/// break existing clients; additions are announced as capabilities instead.
pub const API_VERSION: u32 = 1;

/// Oldest Ferric Desktop release this server still works with.
pub const MIN_CLIENT_VERSION: &str = "0.1.0";

/// A feature a client may rely on. Serialized as a `snake_case` string;
/// names are part of the API and never change meaning once released.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    /// `GET /library`, `GET /games/{id}` and version manifests/chunks.
    Library,
    /// `GET /versions/{id}/delta?from=…` for incremental updates.
    DeltaUpdates,
    /// `GET /versions/{id}/packs/{pack}` (format 2 manifests).
    Packs,
    /// `POST /playtime` and `GET /playtime`.
    Playtime,
    /// `/uploads` for admin clients.
    Uploads,
    /// `/games/{id}/saves` and `/saves/{id}`. Only listed when switched on
    /// in the server config (`[saves] enabled`).
    CloudSaves,
    /// Resumable snapshot uploads in pieces (`/games/{id}/save-uploads`,
    /// `/save-uploads/{id}`) and `Range` on `/saves/{id}`. Listed with
    /// `cloud_saves`.
    SaveChunks,
    /// `POST /reports` for problem reports. Only listed when switched on in
    /// the server config (`[reports] enabled`, the default).
    ProblemReports,
    /// No endpoints: `cover_url` and `banner_url` may hold SteamGridDB
    /// community artwork. Only listed when metadata lookups are on and have a
    /// SteamGridDB API key.
    SteamgriddbArtwork,
    /// `/collections`: the player's favourites and custom collections.
    Collections,
}

/// Capabilities this server offers with `config`, in a stable order.
/// `steamgriddb_key` is whether a SteamGridDB key is in use right now.
pub fn capabilities(config: &Config, steamgriddb_key: bool) -> Vec<Capability> {
    let mut list = vec![
        Capability::Library,
        Capability::DeltaUpdates,
        Capability::Packs,
        Capability::Playtime,
        Capability::Uploads,
    ];
    if config.saves.enabled {
        list.push(Capability::CloudSaves);
        list.push(Capability::SaveChunks);
    }
    if config.reports.enabled {
        list.push(Capability::ProblemReports);
    }
    if config.metadata.enabled && steamgriddb_key {
        list.push(Capability::SteamgriddbArtwork);
    }
    list.push(Capability::Collections);
    list
}

#[derive(Serialize)]
pub struct InfoResponse {
    /// Always `"ferric"`, so a client can tell it reached the right thing.
    server: &'static str,
    version: &'static str,
    api_version: u32,
    min_client_version: &'static str,
    capabilities: Vec<Capability>,
}

impl InfoResponse {
    pub fn new(config: &Config, steamgriddb_key: bool) -> Self {
        InfoResponse {
            server: "ferric",
            version: env!("CARGO_PKG_VERSION"),
            api_version: API_VERSION,
            min_client_version: MIN_CLIENT_VERSION,
            capabilities: capabilities(config, steamgriddb_key),
        }
    }
}

/// Public on purpose: clients need it before they have a token.
#[get("/info")]
pub fn info(state: &State<AppState>) -> Json<InfoResponse> {
    let steamgriddb = state.steamgriddb_key.get().is_some();
    Json(InfoResponse::new(&state.config, steamgriddb))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_saves_follow_config() {
        let mut config = Config::default();
        config.saves.enabled = true;
        assert!(capabilities(&config, false).contains(&Capability::CloudSaves));
        assert!(capabilities(&config, false).contains(&Capability::SaveChunks));
        config.saves.enabled = false;
        let list = capabilities(&config, false);
        assert!(!list.contains(&Capability::CloudSaves));
        assert!(!list.contains(&Capability::SaveChunks));
        assert!(list.contains(&Capability::Library));
    }

    #[test]
    fn problem_reports_follow_config() {
        let mut config = Config::default();
        assert!(capabilities(&config, false).contains(&Capability::ProblemReports));
        config.reports.enabled = false;
        assert!(!capabilities(&config, false).contains(&Capability::ProblemReports));
    }

    #[test]
    fn steamgriddb_needs_a_key_and_metadata() {
        let listed = |config: &Config, key| {
            capabilities(config, key).contains(&Capability::SteamgriddbArtwork)
        };
        let mut config = Config::default();
        assert!(!listed(&config, false));
        assert!(listed(&config, true));
        config.metadata.enabled = false;
        assert!(!listed(&config, true));
    }

    #[test]
    fn capability_names_are_stable() {
        let names = serde_json::to_value([
            Capability::Library,
            Capability::DeltaUpdates,
            Capability::Packs,
            Capability::Playtime,
            Capability::Uploads,
            Capability::CloudSaves,
            Capability::SaveChunks,
            Capability::ProblemReports,
            Capability::SteamgriddbArtwork,
            Capability::Collections,
        ])
        .unwrap();
        assert_eq!(
            names,
            serde_json::json!([
                "library",
                "delta_updates",
                "packs",
                "playtime",
                "uploads",
                "cloud_saves",
                "save_chunks",
                "problem_reports",
                "steamgriddb_artwork",
                "collections"
            ])
        );
    }

    #[test]
    fn min_client_version_is_semver() {
        let parts: Vec<_> = MIN_CLIENT_VERSION.split('.').collect();
        assert_eq!(parts.len(), 3);
        assert!(parts.iter().all(|part| part.parse::<u64>().is_ok()));
    }
}
