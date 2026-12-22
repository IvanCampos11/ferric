//! Storage: every store, what it's used for and how much it holds; adding
//! S3 buckets; choosing where each kind of data goes; backups.
//!
//! Local folder stores are set up in ferric.toml. S3 stores and the
//! choices made here are kept in the database and override ferric.toml.

use std::collections::HashMap;
use std::time::Duration;

use rocket::form::Form;
use rocket::request::FlashMessage;
use rocket::response::{Flash, Redirect};
use rocket::{get, post, Either, FromForm, State};
use rocket_dyn_templates::{context, Template};
use serde::Serialize;

use crate::auth::AdminUser;
use crate::config::{StorageConfig, StorageKind};
use crate::error::{Error, Result};
use crate::secrets::SecretKey;
use crate::state::AppState;
use crate::storage::{self, settings, Origin, LIBRARY_STORE_PREFIX, LOCAL};
use crate::web::{flash_error, flash_success, flash_view, FormResult};

/// Checks that go over the network don't hold the page up for long.
const PING_TIMEOUT: Duration = Duration::from_secs(5);
/// Saving a bucket waits for a real write, read and delete.
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Serialize)]
struct StoreView {
    id: String,
    location: String,
    kind: &'static str,
    origin: Origin,
    /// What it's used for ("cloud saves", "library main", …).
    roles: Vec<String>,
    /// `None` = reachable.
    problem: Option<String>,
    game_objects: i64,
    game_bytes: i64,
    snapshots: i64,
    snapshot_bytes: i64,
}

#[derive(Serialize)]
struct LibraryChoice {
    id: String,
    /// `None` = served from folders.
    storage: Option<String>,
}

async fn usage(pool: &sqlx::SqlitePool, sql: &'static str) -> Result<HashMap<String, (i64, i64)>> {
    Ok(sqlx::query_as::<_, (String, i64, i64)>(sql)
        .fetch_all(pool)
        .await?
        .into_iter()
        .map(|(store, count, bytes)| (store, (count, bytes)))
        .collect())
}

#[get("/admin/storage")]
pub async fn storage_page(
    state: &State<AppState>,
    admin: AdminUser,
    flash: Option<FlashMessage<'_>>,
) -> Result<Template> {
    let blobs = usage(
        &state.pool,
        "SELECT store, COUNT(*), COALESCE(SUM(size), 0) FROM blobs GROUP BY store",
    )
    .await?;
    let snapshots = usage(
        &state.pool,
        "SELECT storage, COUNT(*), COALESCE(SUM(size), 0) FROM save_snapshots GROUP BY storage",
    )
    .await?;

    let stores = &state.stores;
    let assignments = stores.assignments();
    let mut views = Vec::new();
    // Checked side by side, so one slow bucket doesn't add up.
    let all = stores.all();
    let pings = futures_util::future::join_all(all.iter().map(|store| async move {
        match tokio::time::timeout(PING_TIMEOUT, store.ping()).await {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(error.to_string()),
            Err(_) => Some("didn't answer within 5 seconds".into()),
        }
    }))
    .await;
    for (store, problem) in all.iter().zip(pings) {
        let id = store.id();
        let mut roles = Vec::new();
        if assignments.saves == id {
            roles.push("cloud saves".to_string());
        }
        if assignments.artwork == id {
            roles.push("artwork".to_string());
        }
        if assignments.backups == id {
            roles.push("backups".to_string());
        }
        for library in &state.config.libraries {
            if stores.library(&library.id).is_ok_and(|s| s.id() == id) {
                roles.push(format!("games in library {}", library.id));
            }
        }
        let (game_objects, game_bytes) = blobs.get(id).copied().unwrap_or_default();
        let (snapshot_count, snapshot_bytes) = snapshots.get(id).copied().unwrap_or_default();
        views.push(StoreView {
            id: id.to_string(),
            location: store.describe(),
            kind: if store.is_local() {
                "Local folder"
            } else {
                "S3 bucket"
            },
            origin: store.origin(),
            roles,
            problem,
            game_objects,
            game_bytes,
            snapshots: snapshot_count,
            snapshot_bytes,
        });
    }

    // What can be chosen: every store except libraries' hidden ones.
    let choices: Vec<String> = all
        .iter()
        .map(|store| store.id().to_string())
        .filter(|id| !id.starts_with(LIBRARY_STORE_PREFIX))
        .collect();
    let libraries: Vec<LibraryChoice> = state
        .config
        .libraries
        .iter()
        .map(|library| LibraryChoice {
            id: library.id.clone(),
            storage: stores.library_storage(&library.id),
        })
        .collect();

    let latest_backup =
        match tokio::time::timeout(PING_TIMEOUT, crate::backup::latest(stores)).await {
            Ok(Ok(latest)) => latest,
            _ => None,
        };
    Ok(Template::render(
        "admin/storage",
        context! {
            title: "Storage",
            section: "storage",
            user: &admin.0,
            stores: views,
            choices,
            assignments,
            libraries,
            backup_interval: state.config.backup.interval_hours,
            backup_keep: state.config.backup.keep,
            latest_backup: latest_backup.map(|at| {
                at.format(&time::format_description::well_known::Rfc3339).unwrap_or_default()
            }),
            integrity_interval: state.config.integrity.interval_hours,
            integrity_speed: state.config.integrity.max_mib_per_second,
            integrity_running: crate::integrity::is_running(state),
            integrity_report: crate::integrity::last_report(&state.pool).await?,
            integrity_issues: crate::integrity::issues(&state.pool).await?,
            flash: flash_view(flash),
        },
    ))
}

// ------------------------------------------------------- where data goes

#[derive(FromForm)]
pub struct AssignmentsForm {
    saves: String,
    artwork: String,
    backup: String,
    /// `library.<id>` → store id, or "" for "served from folders".
    library: HashMap<String, String>,
}

#[post("/admin/storage/assignments", data = "<form>")]
pub async fn save_assignments(
    state: &State<AppState>,
    _admin: AdminUser,
    form: Form<AssignmentsForm>,
) -> FormResult {
    let stores = &state.stores;
    let usable = |id: &str| -> Result<()> {
        if id.starts_with(LIBRARY_STORE_PREFIX) {
            return Err(Error::bad_request("that storage belongs to a library"));
        }
        let store = stores
            .get(id)
            .map_err(|_| Error::bad_request(format!("unknown storage {id:?}")))?;
        match store.problem() {
            Some(problem) => Err(Error::bad_request(format!(
                "storage {id:?} can't be used: {problem}"
            ))),
            None => Ok(()),
        }
    };
    let mut changes = vec![
        (settings::SAVES.to_string(), form.saves.trim().to_string()),
        (
            settings::ARTWORK.to_string(),
            form.artwork.trim().to_string(),
        ),
        (settings::BACKUP.to_string(), form.backup.trim().to_string()),
    ];
    for (key, value) in &changes {
        if let Err(error) = usable(value) {
            return flash_error(
                "/admin/storage",
                Error::bad_request(format!("{key}: {error}")),
            );
        }
    }
    for (library, value) in &form.library {
        if state.config.library(library).is_none() {
            return flash_error(
                "/admin/storage",
                Error::bad_request(format!("unknown library {library:?}")),
            );
        }
        let value = value.trim();
        if !value.is_empty() {
            if let Err(error) = usable(value) {
                return flash_error("/admin/storage", error);
            }
        }
        changes.push((settings::library_key(library), value.to_string()));
    }

    let before = stores.assignments();
    for (key, value) in &changes {
        settings::set(&state.pool, key, value).await?;
    }
    stores.reload(&state.pool, &state.config).await?;
    // Libraries that now have storage start copying their versions in.
    for id in
        crate::library::content::versions_to_ingest(&state.pool, &state.config, stores).await?
    {
        state.manifests.enqueue_ingest(id);
    }
    let after = stores.assignments();
    let moved = (before.saves != after.saves) || (before.artwork != after.artwork);
    flash_success(
        "/admin/storage",
        if moved {
            "Saved. New files go to the chosen stores right away; use \u{201c}Move existing files\u{201d} to bring older ones over."
        } else {
            "Saved."
        },
    )
}

/// Move cloud saves and artwork into their chosen stores, in the background.
#[post("/admin/storage/migrate")]
pub async fn migrate(state: &State<AppState>, _admin: AdminUser) -> FormResult {
    let state = state.inner().clone();
    tokio::spawn(async move {
        match crate::saves::migrate(&state.pool, &state.config, &state.stores).await {
            Ok(report) => tracing::info!(
                moved = report.moved,
                failed = report.failed,
                "cloud saves moved"
            ),
            Err(error) => tracing::error!(%error, "moving cloud saves failed"),
        }
        match crate::assets::migrate(&state.pool, &state.stores).await {
            Ok(report) => tracing::info!(
                moved = report.moved,
                failed = report.failed,
                "artwork moved"
            ),
            Err(error) => tracing::error!(%error, "moving artwork failed"),
        }
    });
    flash_success(
        "/admin/storage",
        "Moving files in the background. Each copy is checked before the original is deleted; reload this page to watch the numbers change.",
    )
}

// ------------------------------------------------------------ S3 stores

#[derive(FromForm, Default, Serialize)]
pub struct S3Form {
    #[field(default = String::new())]
    id: String,
    #[field(default = String::new())]
    endpoint: String,
    #[field(default = String::new())]
    region: String,
    #[field(default = String::new())]
    bucket: String,
    #[field(default = String::new())]
    prefix: String,
    #[field(default = String::new())]
    access_key_id: String,
    /// Never sent back to the browser. Blank when editing = keep it.
    #[serde(skip)]
    #[field(default = String::new())]
    secret_access_key: String,
    virtual_hosted_style: bool,
    allow_http: bool,
    redirect_downloads: bool,
}

fn optional(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

fn render_form(
    admin: &AdminUser,
    form: &S3Form,
    editing: bool,
    has_secret: bool,
    error: Option<String>,
) -> Template {
    Template::render(
        "admin/storage_s3",
        context! {
            title: if editing { "Edit S3 storage" } else { "Add S3 storage" },
            section: "storage",
            user: &admin.0,
            form,
            editing,
            has_secret,
            error,
        },
    )
}

#[get("/admin/storage/s3/new")]
pub fn new_s3(admin: AdminUser) -> Template {
    let form = S3Form {
        redirect_downloads: true,
        ..Default::default()
    };
    render_form(&admin, &form, false, false, None)
}

#[get("/admin/storage/s3/<id>")]
pub async fn edit_s3(state: &State<AppState>, admin: AdminUser, id: &str) -> Result<Template> {
    let backend = settings::get_backend(&state.pool, id).await?;
    let form = S3Form {
        id: backend.id.clone(),
        endpoint: backend.endpoint.clone().unwrap_or_default(),
        region: backend.region.clone().unwrap_or_default(),
        bucket: backend.bucket.clone(),
        prefix: backend.prefix.clone().unwrap_or_default(),
        access_key_id: backend.access_key_id.clone().unwrap_or_default(),
        secret_access_key: String::new(),
        virtual_hosted_style: backend.virtual_hosted_style,
        allow_http: backend.allow_http,
        redirect_downloads: backend.redirect_downloads,
    };
    Ok(render_form(
        &admin,
        &form,
        true,
        backend.secret_encrypted.is_some(),
        None,
    ))
}

/// Check the form, test the bucket for real, then save it encrypted.
async fn save_s3(
    state: &AppState,
    form: &S3Form,
    existing: Option<&settings::Backend>,
) -> Result<()> {
    let id = form.id.trim();
    if existing.is_none() {
        let valid = !id.is_empty()
            && id.len() <= 40
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !valid {
            return Err(Error::bad_request(
                "the name must be 1-40 letters, digits, '-' or '_' (e.g. \u{201c}b2\u{201d})",
            ));
        }
        if id == LOCAL
            || id == "new"
            || id.starts_with(LIBRARY_STORE_PREFIX)
            || state.stores.get(id).is_ok()
        {
            return Err(Error::bad_request(format!(
                "the name {id:?} is already taken"
            )));
        }
    }
    let bucket =
        optional(&form.bucket).ok_or_else(|| Error::bad_request("enter the bucket name"))?;
    let endpoint = optional(&form.endpoint);
    if let Some(endpoint) = &endpoint {
        if !endpoint.starts_with("https://") && !endpoint.starts_with("http://") {
            return Err(Error::bad_request("the endpoint must start with https://"));
        }
        if endpoint.starts_with("http://") && !form.allow_http {
            return Err(Error::bad_request(
                "the endpoint is plain http://; tick \u{201c}Allow http\u{201d} if that's intended (e.g. MinIO on your LAN)",
            ));
        }
    }
    let access_key_id = optional(&form.access_key_id)
        .ok_or_else(|| Error::bad_request("enter the access key ID"))?;

    let key = SecretKey::load_or_create(&state.config.data_dir)?;
    let secret = match (optional(&form.secret_access_key), existing) {
        (Some(secret), _) => secret,
        (None, Some(existing)) => existing
            .secret_encrypted
            .as_deref()
            .and_then(|sealed| key.decrypt(sealed))
            .ok_or_else(|| Error::bad_request("enter the secret access key"))?,
        (None, None) => return Err(Error::bad_request("enter the secret access key")),
    };

    let entry = StorageConfig {
        id: id.to_string(),
        kind: StorageKind::S3,
        path: None,
        bucket: Some(bucket.clone()),
        region: optional(&form.region),
        endpoint: endpoint.clone(),
        access_key_id: Some(access_key_id.clone()),
        secret_access_key: Some(secret.clone()),
        prefix: optional(&form.prefix).map(|prefix| prefix.trim_matches('/').to_string()),
        virtual_hosted_style: form.virtual_hosted_style,
        allow_http: form.allow_http,
        redirect_downloads: form.redirect_downloads,
    };
    let store = storage::build(&entry, Origin::Admin)
        .map_err(|error| Error::bad_request(error.to_string()))?;
    match tokio::time::timeout(CHECK_TIMEOUT, storage::check(&store)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            return Err(Error::bad_request(format!(
                "Ferric couldn't write to that bucket, so nothing was saved: {error}"
            )))
        }
        Err(_) => return Err(Error::bad_request(
            "the bucket didn't answer within 30 seconds, so nothing was saved; check the endpoint",
        )),
    }
    if existing.is_some() {
        settings::check_same_data(&state.pool, &store).await?;
    }

    settings::save_backend(
        &state.pool,
        &settings::Backend {
            id: id.to_string(),
            bucket,
            region: entry.region.clone(),
            endpoint,
            prefix: entry.prefix.clone(),
            access_key_id: Some(access_key_id),
            secret_encrypted: Some(key.encrypt(&secret)?),
            virtual_hosted_style: form.virtual_hosted_style,
            allow_http: form.allow_http,
            redirect_downloads: form.redirect_downloads,
        },
    )
    .await?;
    state.stores.reload(&state.pool, &state.config).await
}

#[post("/admin/storage/s3", data = "<form>")]
pub async fn create_s3(
    state: &State<AppState>,
    admin: AdminUser,
    form: Form<S3Form>,
) -> Result<Either<Flash<Redirect>, Template>> {
    match save_s3(state, &form, None).await {
        Ok(()) => flash_success(
            "/admin/storage",
            format!(
                "Added storage {:?}: a test file was written, read back and deleted. Choose what goes there below.",
                form.id.trim()
            ),
        )
        .map(Either::Left),
        Err(error) if error.status().code < 500 => Ok(Either::Right(render_form(
            &admin,
            &form,
            false,
            false,
            Some(error.to_string()),
        ))),
        Err(error) => Err(error),
    }
}

#[post("/admin/storage/s3/<id>", data = "<form>")]
pub async fn update_s3(
    state: &State<AppState>,
    admin: AdminUser,
    id: &str,
    form: Form<S3Form>,
) -> Result<Either<Flash<Redirect>, Template>> {
    let existing = settings::get_backend(&state.pool, id).await?;
    let mut form = form.into_inner();
    form.id = existing.id.clone(); // the name can't change: records refer to it
    match save_s3(state, &form, Some(&existing)).await {
        Ok(()) => flash_success(
            "/admin/storage",
            format!("Updated storage {id:?}; the test write worked."),
        )
        .map(Either::Left),
        Err(error) if error.status().code < 500 => Ok(Either::Right(render_form(
            &admin,
            &form,
            true,
            existing.secret_encrypted.is_some(),
            Some(error.to_string()),
        ))),
        Err(error) => Err(error),
    }
}

#[post("/admin/storage/s3/<id>/test")]
pub async fn test_s3(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    let store = state.stores.get(id)?;
    match tokio::time::timeout(CHECK_TIMEOUT, storage::check(&store)).await {
        Ok(Ok(())) => flash_success(
            "/admin/storage",
            format!("Storage {id:?} works: a test file was written, read back and deleted."),
        ),
        Ok(Err(error)) => flash_error(
            "/admin/storage",
            Error::bad_request(format!("Storage {id:?} failed the test: {error}")),
        ),
        Err(_) => flash_error(
            "/admin/storage",
            Error::bad_request(format!("Storage {id:?} didn't answer within 30 seconds.")),
        ),
    }
}

#[post("/admin/storage/s3/<id>/delete")]
pub async fn delete_s3(state: &State<AppState>, _admin: AdminUser, id: &str) -> FormResult {
    settings::get_backend(&state.pool, id).await?;
    let uses = settings::uses(&state.pool, &state.stores, id).await?;
    if !uses.is_empty() {
        return flash_error(
            "/admin/storage",
            Error::bad_request(format!(
                "Storage {id:?} is still in use: {}. Choose other stores and move the files first.",
                uses.join("; ")
            )),
        );
    }
    settings::delete_backend(&state.pool, id).await?;
    state.stores.reload(&state.pool, &state.config).await?;
    flash_success(
        "/admin/storage",
        format!("Removed storage {id:?}. Nothing in the bucket was deleted."),
    )
}

// --------------------------------------------------------------- backups

#[post("/admin/backup")]
pub async fn backup_now(state: &State<AppState>, _admin: AdminUser) -> FormResult {
    match crate::backup::run(&state.pool, &state.config, &state.stores).await {
        Ok(key) => flash_success(
            "/admin/storage",
            format!(
                "Database backed up to {key} in storage {}.",
                state.stores.backups().id()
            ),
        ),
        Err(error) => flash_error(
            "/admin/storage",
            Error::Conflict(format!("Backup failed: {error}")),
        ),
    }
}

// ------------------------------------------------------------- integrity

#[post("/admin/integrity/check")]
pub async fn integrity_check(state: &State<AppState>, _admin: AdminUser) -> FormResult {
    if !crate::integrity::start(state) {
        return flash_success("/admin/storage#integrity", "A check is already running.");
    }
    flash_success(
        "/admin/storage#integrity",
        "Integrity check started. It runs in the background; reload this page to see the results.",
    )
}
