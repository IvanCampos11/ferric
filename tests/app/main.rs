//! End-to-end tests: the real Rocket app against a temp database and a temp
//! game library. One test binary (with modules) keeps link times down.

mod artwork;
mod auth;
mod cleanup;
mod collections;
mod content;
mod csrf;
mod delete;
mod drill;
mod fixtures;
mod integrity;
mod library;
mod limits;
mod loose;
mod notify;
mod packs;
mod pairing;
mod playtime;
mod reports;
mod requests;
mod save_chunks;
mod save_history;
mod saves;
mod scan;
mod steamgriddb;
mod storage;
mod storage_admin;
mod trash;
mod updates;
mod upgrade;
mod uploads;

use std::path::{Path, PathBuf};
use std::time::Duration;

use ferric::auth::{create_user, NewUser, User};
use ferric::config::{
    Config, LibraryConfig, MetadataConfig, SavesConfig, ScanConfig, ServerConfig,
};
use ferric::library::manifest::Layout;
use rocket::http::{ContentType, Header, Status};
use rocket::local::asynchronous::{Client, LocalResponse};
use serde_json::{json, Value};
use sqlx::SqlitePool;
use tempfile::TempDir;

pub const PASSWORD: &str = "correct-horse";

pub struct TestApp {
    pub client: Client,
    config: Config,
    pub pool: SqlitePool,
    pub library: TempDir,
    _data: TempDir,
}

impl TestApp {
    /// Tiny chunks (4 bytes) and no packing, so small test files exercise
    /// multi-chunk downloads.
    pub async fn new() -> Self {
        Self::with_config(|_| {}).await
    }

    pub async fn with_layout(manifest_layout: Layout) -> Self {
        Self::with_config(|config| config.manifest_layout = manifest_layout).await
    }

    /// Test defaults, then `adjust` for anything a test needs different.
    pub async fn with_config(adjust: impl FnOnce(&mut Config)) -> Self {
        let data = tempfile::tempdir().unwrap();
        let library = tempfile::tempdir().unwrap();
        let mut config = test_config(data.path(), library.path());
        adjust(&mut config);

        let pool = ferric::db::connect(&config.database_path()).await.unwrap();
        Self::boot(config, pool, library, data).await
    }

    /// Start on a data directory that already has a database, opening it the
    /// way the server does (pre-upgrade backup, then migrations).
    pub async fn from_existing(data: TempDir) -> Self {
        let library = tempfile::tempdir().unwrap();
        let config = test_config(data.path(), library.path());
        let pool = ferric::upgrade::open(&config).await.unwrap();
        Self::boot(config, pool, library, data).await
    }

    async fn boot(config: Config, pool: SqlitePool, library: TempDir, data: TempDir) -> Self {
        let rocket = ferric::build_rocket(config.clone(), pool.clone())
            .await
            .unwrap();
        let client = Client::tracked(rocket).await.unwrap();
        Self {
            client,
            config,
            pool,
            library,
            _data: data,
        }
    }

    pub async fn user(&self, username: &str, is_admin: bool) -> User {
        create_user(
            &self.pool,
            NewUser {
                username: username.into(),
                display_name: None,
                password: PASSWORD.into(),
                is_admin,
            },
        )
        .await
        .unwrap()
    }

    pub async fn post_form(&self, uri: &str, fields: &[(&str, &str)]) -> LocalResponse<'_> {
        self.client
            .post(uri.to_string())
            .header(ContentType::Form)
            .body(form_encode(fields))
            .dispatch()
            .await
    }

    pub async fn login(&self, username: &str) {
        let response = self
            .post_form("/login", &[("username", username), ("password", PASSWORD)])
            .await;
        assert_eq!(response.status(), Status::SeeOther);
        assert_eq!(location(&response), "/");
    }

    pub async fn logout(&self) {
        self.client.post("/logout").dispatch().await;
    }

    pub async fn get_text(&self, uri: &str) -> (Status, String) {
        let response = self.client.get(uri.to_string()).dispatch().await;
        let status = response.status();
        (status, response.into_string().await.unwrap_or_default())
    }

    pub async fn api_get(&self, uri: &str, token: &str) -> (Status, Value) {
        let response = self
            .client
            .get(uri.to_string())
            .header(bearer(token))
            .dispatch()
            .await;
        let status = response.status();
        let body = response.into_string().await.unwrap_or_default();
        (status, serde_json::from_str(&body).unwrap_or(Value::Null))
    }

    pub async fn api_post(&self, uri: &str, token: Option<&str>, body: Value) -> (Status, Value) {
        let mut request = self
            .client
            .post(uri.to_string())
            .header(ContentType::JSON)
            .body(body.to_string());
        if let Some(token) = token {
            request = request.header(bearer(token));
        }
        let response = request.dispatch().await;
        let status = response.status();
        let body = response.into_string().await.unwrap_or_default();
        (status, serde_json::from_str(&body).unwrap_or(Value::Null))
    }

    /// Run the whole device-pairing flow as the currently signed-in user and
    /// return the client token.
    pub async fn pair_client(&self, name: &str) -> String {
        let (status, started) = self
            .api_post(
                "/api/v1/client/pair/start",
                None,
                json!({ "name": name, "platform": "linux" }),
            )
            .await;
        assert_eq!(status, Status::Ok, "{started}");
        let code = started["user_code"].as_str().unwrap();
        let response = self.post_form("/device/approve", &[("code", code)]).await;
        assert_eq!(location(&response), "/account");

        let (status, polled) = self
            .api_post(
                "/api/v1/client/pair/poll",
                None,
                json!({ "poll_token": started["poll_token"] }),
            )
            .await;
        assert_eq!(status, Status::Ok);
        assert_eq!(polled["status"], "approved");
        polled["token"].as_str().unwrap().to_string()
    }

    pub fn write_file(&self, relative: &str, contents: &[u8]) -> PathBuf {
        let path = self.library.path().join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, contents).unwrap();
        path
    }

    pub fn config(&self) -> Config {
        self.config.clone()
    }

    /// The running app's stores (they see changes made on the admin page).
    pub fn stores(&self) -> ferric::storage::Stores {
        self.client
            .rocket()
            .state::<ferric::state::AppState>()
            .unwrap()
            .stores
            .clone()
    }

    pub fn data_path(&self) -> &Path {
        &self.config.data_dir
    }

    pub fn library_path(&self) -> &Path {
        self.library.path()
    }

    /// Wait for the background worker to finish indexing (or re-indexing)
    /// a version.
    pub async fn wait_for_manifest(&self, version_id: &str) -> String {
        for _ in 0..200 {
            let version = ferric::library::get_version(&self.pool, version_id)
                .await
                .unwrap();
            if version.manifest_status != "pending" && !version.reindexing {
                return version.manifest_status;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("manifest for {version_id} never finished");
    }
}

pub fn bearer(token: &str) -> Header<'static> {
    Header::new("Authorization", format!("Bearer {token}"))
}

pub fn location(response: &LocalResponse<'_>) -> String {
    response
        .headers()
        .get_one("Location")
        .unwrap_or_default()
        .to_string()
}

pub fn form_encode(fields: &[(&str, &str)]) -> String {
    fn encode(value: &str) -> String {
        value
            .bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    (b as char).to_string()
                }
                _ => format!("%{b:02X}"),
            })
            .collect()
    }
    fields
        .iter()
        .map(|(key, value)| format!("{}={}", encode(key), encode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

/// The config every test app starts from.
fn test_config(data: &Path, library: &Path) -> Config {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));

    let defaults = Config::default();
    Config {
        data_dir: data.to_path_buf(),
        server: ServerConfig {
            templates_dir: root.join("templates"),
            static_dir: root.join("static"),
            ..defaults.server
        },
        libraries: vec![LibraryConfig {
            id: "main".into(),
            path: library.to_path_buf(),
            storage: None,
        }],
        scan: ScanConfig {
            interval_minutes: 0,
            auto_import: false,
            settle_seconds: 0,
        },
        metadata: MetadataConfig {
            enabled: false,
            ..Default::default()
        },
        manifest_layout: Layout {
            chunk_size: 4,
            pack_threshold: 0,
            pack_size: 0,
        },
        saves: SavesConfig {
            enabled: true,
            max_snapshot_mib: 1,
            keep: 3,
            ..Default::default()
        },
        // Tests trigger backups themselves.
        backup: ferric::config::BackupConfig {
            interval_hours: 0,
            ..Default::default()
        },
        ..defaults
    }
}
