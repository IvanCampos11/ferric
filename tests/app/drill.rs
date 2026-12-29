//! `ferric restore-drill`: restore the newest backup into a scratch folder
//! and check it.

use std::path::Path;

use std::io::{BufRead, BufReader, Write};
use std::sync::{Arc, Mutex};

use ferric::config::{StorageConfig, StorageKind};
use ferric::secrets::{key_path, SecretKey};
use ferric::storage::settings;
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

async fn run(app: &TestApp) -> drill::Report {
    let work = tempfile::tempdir().unwrap();
    drill::run(&app.config(), &options(work.path()))
        .await
        .unwrap()
}

fn has_problem(report: &drill::Report, text: &str) -> bool {
    report.problems.iter().any(|p| p.contains(text))
}

/// Choose an admin-added bucket for backups, as the Storage page does.
async fn back_up_to_bucket(app: &TestApp, endpoint: &str) {
    let key = SecretKey::load_or_create(&app.config().data_dir).unwrap();
    let bucket = settings::Backend {
        id: "offsite".into(),
        bucket: "ferric".into(),
        region: Some("garage".into()),
        endpoint: Some(endpoint.into()),
        prefix: None,
        access_key_id: Some("GKexample".into()),
        secret_encrypted: Some(key.encrypt("very-secret").unwrap()),
        virtual_hosted_style: false,
        allow_http: true,
        redirect_downloads: true,
    };
    settings::save_backend(&app.pool, &bucket).await.unwrap();
    settings::set(&app.pool, settings::BACKUP, "offsite")
        .await
        .unwrap();
}

/// Just enough of S3 to list and download one object. Returns its endpoint
/// and the request lines it was sent.
fn fake_bucket(key: String, body: Vec<u8>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&requests);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let Some(Ok(request)) = lines.next() else {
                continue;
            };
            for line in lines {
                if line.unwrap().is_empty() {
                    break;
                }
            }
            seen.lock().unwrap().push(request.clone());
            let reply = if request.contains("list-type=2") {
                format!(
                    "<ListBucketResult><Name>ferric</Name><IsTruncated>false</IsTruncated>\
                     <Contents><Key>{key}</Key><Size>{}</Size><ETag>\"1\"</ETag>\
                     <LastModified>2026-01-01T00:00:00.000Z</LastModified></Contents>\
                     </ListBucketResult>",
                    body.len()
                )
                .into_bytes()
            } else {
                body.clone()
            };
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"1\"\r\n\
                 Last-Modified: Thu, 01 Jan 2026 00:00:00 GMT\r\nConnection: close\r\n\r\n",
                reply.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(&reply).unwrap();
        }
    });
    (endpoint, requests)
}

#[rocket::async_test]
async fn the_drill_reads_the_bucket_chosen_on_the_admin_page() {
    let app = TestApp::new().await;
    setup(&app).await;
    // An empty backup left behind in the data folder.
    let leftover = app.config().data_dir.join("backups");
    std::fs::create_dir_all(&leftover).unwrap();
    std::fs::write(leftover.join("ferric-20200101-000000.db"), b"old").unwrap();
    let key = backup::run(&app.pool, &app.config(), &app.stores())
        .await
        .unwrap();
    let body = std::fs::read(app.config().data_dir.join(&key)).unwrap();
    std::fs::remove_file(app.config().data_dir.join(&key)).unwrap();

    let (endpoint, requests) = fake_bucket(key.clone(), body);
    back_up_to_bucket(&app, &endpoint).await;
    let report = run(&app).await;
    assert!(report.passed(), "{}", report.render());
    assert_eq!(report.backup.as_deref(), Some(key.as_str()));
    assert!(report
        .render()
        .contains("backup store: offsite (s3://ferric"));
    // Nothing was written to the bucket.
    let requests = requests.lock().unwrap();
    assert!(!requests.is_empty());
    assert!(
        requests.iter().all(|line| line.starts_with("GET ")),
        "{requests:?}"
    );
}

#[rocket::async_test]
async fn the_drill_does_not_fall_back_from_an_unusable_bucket() {
    let app = TestApp::new().await;
    setup(&app).await;
    backup::run(&app.pool, &app.config(), &app.stores())
        .await
        .unwrap();
    back_up_to_bucket(&app, "http://127.0.0.1:9").await;

    // Unreachable.
    let report = run(&app).await;
    assert!(
        has_problem(&report, "couldn't list backups"),
        "{}",
        report.render()
    );
    assert_eq!(report.backup, None);

    // No secret.key: the secret can't be decrypted, and none is created.
    let secret = key_path(&app.config().data_dir);
    std::fs::remove_file(&secret).unwrap();
    let report = run(&app).await;
    assert!(has_problem(&report, "decrypted"), "{}", report.render());
    assert_eq!(report.backup, None);
    assert!(!secret.exists());
}

#[rocket::async_test]
async fn the_drill_uses_the_admin_page_choice_and_fails_on_a_stale_backup() {
    let disk = tempfile::tempdir().unwrap();
    let path = disk.path().to_path_buf();
    let app = TestApp::with_config(|config| {
        config.storage.push(StorageConfig {
            id: "disk2".into(),
            kind: StorageKind::Local,
            path: Some(path.clone()),
            bucket: None,
            region: None,
            endpoint: None,
            access_key_id: None,
            secret_access_key: None,
            prefix: None,
            virtual_hosted_style: false,
            allow_http: false,
            redirect_downloads: true,
        });
    })
    .await;
    setup(&app).await;
    let fresh = backup::run(&app.pool, &app.config(), &app.stores())
        .await
        .unwrap();
    // Only the copy in the chosen store is old.
    let old = "backups/ferric-20200101-000000.db";
    std::fs::create_dir_all(path.join("backups")).unwrap();
    std::fs::copy(app.config().data_dir.join(fresh), path.join(old)).unwrap();
    settings::set(&app.pool, settings::BACKUP, "disk2")
        .await
        .unwrap();

    let report = run(&app).await;
    assert_eq!(report.backup.as_deref(), Some(old));
    assert!(has_problem(&report, "days old"), "{}", report.render());

    let work = tempfile::tempdir().unwrap();
    let lenient = drill::Options {
        max_age_days: Some(100_000),
        ..options(work.path())
    };
    let report = drill::run(&app.config(), &lenient).await.unwrap();
    assert!(report.passed(), "{}", report.render());
}

#[rocket::async_test]
async fn the_drill_fails_on_a_backup_without_users() {
    let app = TestApp::new().await;
    backup::run(&app.pool, &app.config(), &app.stores())
        .await
        .unwrap();
    let report = run(&app).await;
    assert!(report.passed(), "{}", report.render());

    app.user("admin", true).await;
    let report = run(&app).await;
    assert!(has_problem(&report, "no users"), "{}", report.render());
}

#[rocket::async_test]
async fn the_drill_leaves_the_live_database_alone() {
    let app = TestApp::new().await;
    backup::run(&app.pool, &app.config(), &app.stores())
        .await
        .unwrap();
    // A live database with a migration pending must stay that way.
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version = 22")
        .execute(&app.pool)
        .await
        .unwrap();
    let database = app.config().database_path();
    let wal = database.with_extension("db-wal");
    let before = (std::fs::read(&database).unwrap(), std::fs::read(&wal).ok());

    let report = run(&app).await;
    assert!(report.passed(), "{}", report.render());
    let after = (std::fs::read(&database).unwrap(), std::fs::read(&wal).ok());
    assert!(before == after, "the drill changed the live database");
    assert!(!key_path(&app.config().data_dir).exists());
}
