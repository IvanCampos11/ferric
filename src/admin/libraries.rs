//! Libraries: folders waiting to be imported, scans.

use rocket::form::Form;
use rocket::request::FlashMessage;
use rocket::{get, post, FromForm, State};
use rocket_dyn_templates::{context, Template};
use serde::Serialize;

use super::game_url;
use crate::auth::AdminUser;
use crate::error::Result;
use crate::library::{loose_import, scan, Platform};
use crate::state::AppState;
use crate::web::{flash_error, flash_success, flash_view, FormResult};

#[derive(Serialize)]
struct LibraryView {
    #[serde(flatten)]
    scan: scan::LibraryScan,
    /// Store holding its game files (`None`: served from folders).
    storage: Option<String>,
    games: i64,
}

#[get("/admin/libraries")]
pub async fn libraries_page(
    state: &State<AppState>,
    admin: AdminUser,
    flash: Option<FlashMessage<'_>>,
) -> Result<Template> {
    let mut libraries = Vec::new();
    for scan in scan::scan_libraries(&state.pool, &state.config).await? {
        let games: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM games WHERE library_id = ?")
            .bind(&scan.id)
            .fetch_one(&state.pool)
            .await?;
        let storage = state.stores.library_storage(&scan.id);
        libraries.push(LibraryView {
            scan,
            storage,
            games,
        });
    }
    let default_keep = crate::library::cleanup::default_keep(&state.pool).await?;
    let (cleanup, _) = crate::library::cleanup::plan_all(&state.pool).await?;
    let last_scan = state
        .last_scan
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    Ok(Template::render(
        "admin/libraries",
        context! {
            title: "Libraries",
            section: "libraries",
            user: &admin.0,
            libraries,
            default_keep,
            cleanup,
            consoles: Platform::ALL
                .into_iter()
                .filter(|platform| platform.is_emulated())
                .map(Platform::as_str)
                .collect::<Vec<_>>(),
            scan_summary: last_scan.as_ref().map(|report| report.summary()),
            last_scan,
            auto_scan: state.config.scan.auto_import && state.config.scan.interval_minutes > 0,
            scan_interval: state.config.scan.interval_minutes,
            flash: flash_view(flash),
        },
    ))
}

#[post("/admin/scan")]
pub async fn scan_now(state: &State<AppState>, _admin: AdminUser) -> FormResult {
    let report = scan::run(state).await?;
    flash_success(
        "/admin/libraries",
        format!("Scan finished. {}", report.summary()),
    )
}

#[derive(FromForm)]
pub struct ImportFileForm {
    library_id: String,
    path: String,
    platform: String,
    title: String,
}

/// Import one loose game file (ROM, disc image) as a game.
#[post("/admin/libraries/import-file", data = "<form>")]
pub async fn import_file(
    state: &State<AppState>,
    _admin: AdminUser,
    form: Form<ImportFileForm>,
) -> FormResult {
    let platform = Platform::parse(&form.platform);
    let (game, version) = match loose_import::import(
        state,
        &form.library_id,
        &form.path,
        platform,
        Some(&form.title),
    )
    .await
    {
        Ok(imported) => imported,
        Err(error) => return flash_error("/admin/libraries", error),
    };
    state.manifests.enqueue(&version.id);
    state.metadata.request(&state.pool, &game.id, false).await?;
    state.notify.game_added(&game.title);
    flash_success(
        game_url(&game.id, "versions"),
        format!("Imported \"{}\". Its file is being indexed.", game.title),
    )
}
