//! Problem reports from desktop clients: storing, grouping, admin pages and
//! API, limits and pruning.

use rocket::http::{ContentType, Status};
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

use super::notify::{mock_webhook, next};
use super::saves::setup;
use super::{bearer, TestApp};

fn ago(minutes: i64) -> String {
    (OffsetDateTime::now_utc() - Duration::minutes(minutes))
        .format(&Rfc3339)
        .unwrap()
}

fn umu_report(id: &str, game_id: &str) -> Value {
    json!({
        "id": id,
        "kind": "game_exit",
        "occurred_at": ago(1),
        "game_id": game_id,
        "exit_code": 1,
        "runtime_seconds": 0.8,
        "runner": "umu",
        "os": "Arch Linux",
        "kernel": "6.12.4-arch1-1",
        "app_version": "0.9.0",
        "hint": "umu-python-mismatch",
        "summary": "Your system's umu-launcher and Python packages are out of sync. Run a full system update.",
        "error_line": "ImportError: ~/x/_zstd.so: undefined symbol: ZSTD_defaultCLevel",
        "game_log": "Traceback (most recent call last):\nImportError: undefined symbol <b>\nsent token=abc123 to x\n",
        "app_log": "game exited with code 1 after 0.8 s"
    })
}

async fn send(app: &TestApp, token: &str, body: Value) -> Status {
    app.api_post("/api/v1/client/reports", Some(token), body)
        .await
        .0
}

async fn problems(app: &TestApp, token: &str, query: &str) -> Vec<Value> {
    let (status, body) = app
        .api_get(&format!("/api/v1/client/problems{query}"), token)
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    body["problems"].as_array().unwrap().clone()
}

#[rocket::async_test]
async fn reports_are_grouped_and_resends_stored_once() {
    let app = TestApp::new().await;
    let game_id = setup(&app).await;
    let token = app.pair_client("Desktop").await;

    let (status, me) = app.api_get("/api/v1/client/me", &token).await;
    assert_eq!(status, Status::Ok);
    assert!(me["server"]["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("problem_reports")));

    assert_eq!(
        send(&app, &token, umu_report("r-1", &game_id)).await,
        Status::NoContent
    );
    // A resend after a timeout changes nothing.
    assert_eq!(
        send(&app, &token, umu_report("r-1", &game_id)).await,
        Status::NoContent
    );
    // Same cause, another occurrence: same problem.
    let mut again = umu_report("r-2", &game_id);
    again["count"] = json!(3);
    again["error_line"] = json!("ImportError: something else entirely");
    assert_eq!(send(&app, &token, again).await, Status::NoContent);
    // No hint: grouped by the error line, numbers ignored.
    for (id, pid) in [("r-3", 4123), ("r-4", 977)] {
        let body = json!({
            "id": id, "kind": "game_crash", "occurred_at": ago(1), "signal": "SIGSEGV",
            "error_line": format!("Segmentation fault (pid {pid})"),
        });
        assert_eq!(send(&app, &token, body).await, Status::NoContent);
    }

    let list = problems(&app, &token, "").await;
    assert_eq!(list.len(), 2, "{list:?}");
    let umu = list
        .iter()
        .find(|p| p["kind"] == "game_exit")
        .unwrap()
        .clone();
    assert_eq!(umu["title"], "Game closed right after starting");
    assert_eq!(umu["hint"], "umu-python-mismatch");
    assert!(umu["headline"]
        .as_str()
        .unwrap()
        .starts_with("Your system's umu-launcher"));
    assert_eq!(umu["reports"], 2);
    assert_eq!(umu["occurrences"], 4);
    assert_eq!(umu["clients"], 1);
    assert_eq!(umu["games"], 1);
    let crash = list.iter().find(|p| p["kind"] == "game_crash").unwrap();
    assert_eq!(crash["reports"], 2);
    assert_eq!(crash["games"], 0);

    let id = umu["id"].as_str().unwrap();
    let (status, detail) = app
        .api_get(&format!("/api/v1/client/problems/{id}"), &token)
        .await;
    assert_eq!(status, Status::Ok, "{detail}");
    let reports = detail["reports"].as_array().unwrap();
    assert_eq!(reports.len(), 2);
    let first = reports.iter().find(|r| r["occurrences"] == 1).unwrap();
    assert_eq!(first["game_title"], "Game");
    assert_eq!(first["client_name"], "Desktop");
    assert_eq!(first["runner"], "umu");
    assert_eq!(first["exit_code"], 1);
    // Secrets are scrubbed again on the server.
    let log = first["game_log"].as_str().unwrap();
    assert!(log.contains("token=<redacted>"), "{log}");
    assert!(!log.contains("abc123"));

    // Polling: nothing received after the newest last_seen_at.
    let newest = list[0]["last_seen_at"].as_str().unwrap();
    let encoded = newest.replace('+', "%2B");
    assert!(problems(&app, &token, &format!("?since={encoded}"))
        .await
        .is_empty());
    assert_eq!(
        problems(&app, &token, &format!("?since={}", ago(60)))
            .await
            .len(),
        2
    );
    let (status, _) = app
        .api_get("/api/v1/client/problems?since=yesterday", &token)
        .await;
    assert_eq!(status, Status::BadRequest);

    // The admin pages show the same, escaped.
    let (status, page) = app.get_text("/admin/problems").await;
    assert_eq!(status, Status::Ok);
    assert!(page.contains("Game closed right after starting"), "{page}");
    assert!(page.contains("Segmentation fault (pid 4123)"), "{page}");
    let (status, page) = app.get_text(&format!("/admin/problems/{id}")).await;
    assert_eq!(status, Status::Ok);
    assert!(page.contains("undefined symbol &lt;b&gt;"), "{page}");
    assert!(page.contains("Arch Linux"));
}

#[rocket::async_test]
async fn only_admins_read_problems_and_clients_must_sign_in() {
    let app = TestApp::new().await;
    setup(&app).await;
    app.user("kid", false).await;
    app.logout().await;
    app.login("kid").await;
    let token = app.pair_client("Kid's PC").await;

    let report = json!({ "id": "x1", "kind": "install_failed", "occurred_at": ago(1),
                         "summary": "Not enough disk space." });
    assert_eq!(send(&app, &token, report.clone()).await, Status::NoContent);
    let (status, _) = app.api_get("/api/v1/client/problems", &token).await;
    assert_eq!(status, Status::Forbidden);
    let (status, _) = app.api_post("/api/v1/client/reports", None, report).await;
    assert_eq!(status, Status::Unauthorized);
    let (status, _) = app.get_text("/admin/problems").await;
    assert_ne!(status, Status::Ok);
}

#[rocket::async_test]
async fn bad_large_and_too_many_reports_are_refused() {
    let app = TestApp::new().await;
    setup(&app).await;
    let token = app.pair_client("Desktop").await;

    for bad in [
        json!({ "id": "a b", "kind": "game_exit", "occurred_at": ago(1) }),
        json!({ "id": "ok", "kind": "Game Exit", "occurred_at": ago(1) }),
        json!({ "id": "ok", "kind": "game_exit", "occurred_at": "soon" }),
        json!({ "id": "ok", "kind": "game_exit", "occurred_at": ago(1), "hint": "../x" }),
    ] {
        assert_eq!(
            send(&app, &token, bad.clone()).await,
            Status::BadRequest,
            "{bad}"
        );
    }

    let huge = json!({ "id": "big", "kind": "game_exit", "occurred_at": ago(1),
                       "game_log": "x".repeat(300 * 1024) });
    let response = app
        .client
        .post("/api/v1/client/reports")
        .header(ContentType::JSON)
        .header(bearer(&token))
        .body(huge.to_string())
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::PayloadTooLarge);

    // Long logs within the body limit keep their end.
    let mut log = "old line\n".repeat(10_000);
    log.push_str("the last line\n");
    let long = json!({ "id": "long", "kind": "game_exit", "occurred_at": ago(1),
                       "game_log": log });
    assert_eq!(send(&app, &token, long).await, Status::NoContent);
    let stored: String =
        sqlx::query_scalar("SELECT game_log FROM problem_reports WHERE client_report_id = 'long'")
            .fetch_one(&app.pool)
            .await
            .unwrap();
    assert!(stored.len() <= 64 * 1024 + 32);
    assert!(stored.starts_with("[earlier lines cut]\n"));
    assert!(stored.ends_with("the last line\n"));

    // 4 refused + 1 too large + 1 stored so far count against the hour.
    let mut statuses = Vec::new();
    for index in 0..30 {
        let body = json!({ "id": format!("n{index}"), "kind": "game_exit",
                           "occurred_at": ago(1) });
        statuses.push(send(&app, &token, body).await);
    }
    assert!(statuses.contains(&Status::TooManyRequests), "{statuses:?}");
    assert_eq!(statuses.last(), Some(&Status::TooManyRequests));
}

#[rocket::async_test]
async fn resolved_problems_reopen_only_for_new_occurrences() {
    let app = TestApp::new().await;
    let game_id = setup(&app).await;
    let token = app.pair_client("Desktop").await;
    assert_eq!(
        send(&app, &token, umu_report("r-1", &game_id)).await,
        Status::NoContent
    );
    let id = problems(&app, &token, "").await[0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let response = app
        .post_form(&format!("/admin/problems/{id}/resolve"), &[])
        .await;
    assert_eq!(response.status(), Status::SeeOther);
    assert!(problems(&app, &token, "").await.is_empty());
    assert_eq!(problems(&app, &token, "?resolved=true").await.len(), 1);
    let (_, page) = app.get_text("/admin/problems?resolved=true").await;
    assert!(page.contains("Reopen"));

    // Pretend it was resolved half an hour ago.
    let half_hour_ago =
        OffsetDateTime::now_utc().replace_nanosecond(0).unwrap() - Duration::minutes(30);
    sqlx::query("UPDATE problem_groups SET resolved_at = ?")
        .bind(half_hour_ago)
        .execute(&app.pool)
        .await
        .unwrap();
    // Stuck in a queue since before the fix: stays resolved.
    let mut old = umu_report("r-old", &game_id);
    old["occurred_at"] = json!(ago(120));
    assert_eq!(send(&app, &token, old).await, Status::NoContent);
    assert!(problems(&app, &token, "").await.is_empty());
    // Happened again after the fix: open again.
    assert_eq!(
        send(&app, &token, umu_report("r-new", &game_id)).await,
        Status::NoContent
    );
    let open = problems(&app, &token, "").await;
    assert_eq!(open.len(), 1);
    assert_eq!(open[0]["resolved_at"], Value::Null);
    assert_eq!(open[0]["reports"], 3);
}

#[rocket::async_test]
async fn old_reports_are_pruned_with_their_groups() {
    let app = TestApp::new().await;
    let game_id = setup(&app).await;
    let token = app.pair_client("Desktop").await;
    send(&app, &token, umu_report("r-1", &game_id)).await;
    send(
        &app,
        &token,
        json!({ "id": "r-2", "kind": "save_sync_failed", "occurred_at": ago(1) }),
    )
    .await;
    let old = OffsetDateTime::now_utc().replace_nanosecond(0).unwrap() - Duration::days(91);
    sqlx::query("UPDATE problem_reports SET received_at = ? WHERE client_report_id = 'r-1'")
        .bind(old)
        .execute(&app.pool)
        .await
        .unwrap();

    assert_eq!(ferric::reports::prune(&app.pool, 90).await.unwrap(), 1);
    let left = problems(&app, &token, "").await;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0]["kind"], "save_sync_failed");
    assert_eq!(ferric::reports::prune(&app.pool, 90).await.unwrap(), 0);
}

#[rocket::async_test]
async fn switched_off_reports_are_not_offered() {
    let app = TestApp::with_config(|config| config.reports.enabled = false).await;
    setup(&app).await;
    let token = app.pair_client("Desktop").await;
    let (_, me) = app.api_get("/api/v1/client/me", &token).await;
    assert!(!me["server"]["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("problem_reports")));
    let report = json!({ "id": "r", "kind": "game_exit", "occurred_at": ago(1) });
    assert_eq!(send(&app, &token, report).await, Status::NotFound);
    let (status, page) = app.get_text("/admin/problems").await;
    assert_eq!(status, Status::Ok);
    assert!(page.contains("Problem reports are off"));
}

#[rocket::async_test]
async fn new_problems_notify_the_webhook() {
    let (url, mut requests) = mock_webhook(204).await;
    let app = TestApp::with_config(|config| {
        config.notifications.webhook_url = Some(url.clone());
    })
    .await;
    app.user("admin", true).await;
    app.login("admin").await;
    let token = app.pair_client("Desktop").await;

    let report = json!({
        "id": "r-1", "kind": "game_exit", "occurred_at": ago(1),
        "hint": "missing-vulkan", "summary": "Vulkan isn't installed @everyone",
        "error_line": "vkCreateInstance failed in ~/x/game"
    });
    assert_eq!(send(&app, &token, report).await, Status::NoContent);
    let message = next(&mut requests).await;
    assert_eq!(
        message,
        "New problem reported by a desktop client: Game closed right after starting: \
         Vulkan isn't installed @\u{200b}everyone. See Problems in the admin pages."
    );
    assert!(!message.contains('/'), "no paths: {message}");
}
