//! `ferric restore-drill`: restore the newest backup into a scratch folder
//! and check it.

use std::path::Path;

use ferric::{backup, drill};
use rocket::http::Status;

use super::saves::{setup, upload, zip};
use super::TestApp;

fn options(work: &Path) -> drill::Options {
    drill::Options {
        work_dir: Some(work.to_path_buf()),
        ..Default::default()
    }
}

fn rows(report: &drill::Report, table: &str) -> i64 {
    report
        .counts
        .iter()
        .find(|(name, _)| *name == table)
        .map(|(_, count)| *count)
        .unwrap()
}

/// Overwrite the first file under `dir`; false if there is none.
fn corrupt_first_file(dir: &Path) -> bool {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if corrupt_first_file(&path) {
                return true;
            }
        } else {
            std::fs::write(&path, b"damaged").unwrap();
            return true;
        }
    }
    false
}

#[rocket::async_test]
async fn the_drill_restores_the_latest_backup_and_reads_samples_back() {
    let app = TestApp::new().await;
    let game_id = setup(&app).await;
    let token = app.pair_client("PC").await;
    let (status, _) = upload(&app, &token, &game_id, "", &zip("save")).await;
    assert_eq!(status, Status::Created);
    let key = backup::run(&app.pool, &app.config(), &app.stores())
        .await
        .unwrap();

    let work = tempfile::tempdir().unwrap();
    let report = drill::run(&app.config(), &options(work.path()))
        .await
        .unwrap();
    assert!(report.passed(), "{}", report.render());
    assert_eq!(report.backup.as_deref(), Some(key.as_str()));
    assert_eq!(rows(&report, "users"), 1);
    assert_eq!(rows(&report, "games"), 1);
    assert_eq!(rows(&report, "save_snapshots"), 1);
    assert_eq!(report.sampled_saves, 1);
    assert!(report.render().contains("restore drill passed"));
    // The scratch copy is gone.
    assert_eq!(std::fs::read_dir(work.path()).unwrap().count(), 0);
}

#[rocket::async_test]
async fn the_drill_finds_a_save_that_no_longer_matches() {
    let app = TestApp::new().await;
    let game_id = setup(&app).await;
    let token = app.pair_client("PC").await;
    upload(&app, &token, &game_id, "", &zip("save")).await;
    backup::run(&app.pool, &app.config(), &app.stores())
        .await
        .unwrap();
    assert!(corrupt_first_file(&app.config().data_dir.join("saves")));

    let work = tempfile::tempdir().unwrap();
    let report = drill::run(&app.config(), &options(work.path()))
        .await
        .unwrap();
    assert!(!report.passed());
    assert!(
        report.problems.iter().any(|p| p.contains("SHA-256")),
        "{}",
        report.render()
    );
    assert_eq!(report.sampled_saves, 0);
    assert!(report.render().contains("restore drill FAILED"));
}

#[rocket::async_test]
async fn the_drill_fails_without_a_backup() {
    let app = TestApp::new().await;
    let work = tempfile::tempdir().unwrap();
    let report = drill::run(&app.config(), &options(work.path()))
        .await
        .unwrap();
    assert!(!report.passed());
    assert!(report.problems[0].contains("no database backup"));
    assert_eq!(std::fs::read_dir(work.path()).unwrap().count(), 0);
}
