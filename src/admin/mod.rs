//! Admin pages, one module per section of the sidebar.
//!
//! * `overview`: totals, what needs attention, recent activity
//! * `games` and `versions`: the game list and each game's tabs
//! * `cleanup`: deleting old versions, "keep the newest N"
//! * `libraries`: folders to import and scans
//! * `uploads`: uploads in progress from desktop clients
//! * `problems`: problems reported by desktop clients
//! * `requests`: games players asked for
//! * `users`: accounts and invites
//! * `trash`: deleted games and users, restore or remove now
//! * `storage`: stores and backups
//! * `artwork`: the SteamGridDB API key

mod artwork;
mod cleanup;
mod games;
mod libraries;
mod overview;
mod problems;
mod requests;
mod storage;
mod trash;
mod uploads;
mod users;
mod versions;

use rocket::{routes, Route};

pub fn routes() -> Vec<Route> {
    routes![
        overview::overview,
        games::games_page,
        games::import_game,
        games::game_page,
        games::update_game,
        games::fetch_metadata,
        games::upload_images,
        games::remove_image,
        games::archive_game,
        games::unarchive_game,
        games::delete_game,
        games::update_save_locations,
        trash::trash_page,
        trash::restore_game,
        trash::purge_game,
        trash::restore_user,
        trash::purge_user,
        trash::delete_user_page,
        trash::delete_user,
        versions::import_version,
        versions::update_version,
        versions::make_current,
        versions::rescan_version,
        versions::free_version_folder,
        versions::retry_copy,
        cleanup::confirm_delete,
        cleanup::delete_version,
        cleanup::set_game_keep,
        cleanup::prune_game,
        cleanup::set_default_keep,
        cleanup::prune_all,
        libraries::libraries_page,
        libraries::scan_now,
        libraries::import_file,
        uploads::uploads_page,
        uploads::cancel_upload,
        problems::problems_page,
        problems::problem_page,
        problems::resolve_problem,
        problems::reopen_problem,
        requests::requests_page,
        requests::set_request_status,
        requests::delete_request,
        users::users_page,
        users::create_invite,
        users::delete_invite,
        users::disable_user,
        users::enable_user,
        users::promote_user,
        users::demote_user,
        storage::storage_page,
        storage::save_assignments,
        storage::migrate,
        storage::new_s3,
        storage::edit_s3,
        storage::create_s3,
        storage::update_s3,
        storage::test_s3,
        storage::delete_s3,
        storage::backup_now,
        storage::integrity_check,
        artwork::artwork_page,
        artwork::save_steamgriddb_key,
        artwork::remove_steamgriddb_key,
    ]
}

/// A game's admin page, on one of its tabs.
pub fn game_url(game_id: &str, tab: &str) -> String {
    format!("/admin/games/{game_id}?tab={tab}")
}
