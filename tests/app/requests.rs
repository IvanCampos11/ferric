//! Game requests: players see only their own, admins manage them all.

use ferric::{auth, requests};
use rocket::http::Status;

use super::{location, TestApp};

async fn submit(app: &TestApp, title: &str, note: &str) {
    let response = app
        .post_form("/requests", &[("title", title), ("note", note)])
        .await;
    assert_eq!(response.status(), Status::SeeOther);
    assert_eq!(location(&response), "/requests");
}

/// Every request's title and status, oldest first.
async fn stored(app: &TestApp) -> Vec<(String, String)> {
    sqlx::query_as("SELECT title, status FROM game_requests ORDER BY rowid")
        .fetch_all(&app.pool)
        .await
        .unwrap()
}

async fn first_id(app: &TestApp) -> String {
    sqlx::query_scalar("SELECT id FROM game_requests ORDER BY rowid LIMIT 1")
        .fetch_one(&app.pool)
        .await
        .unwrap()
}

#[rocket::async_test]
async fn players_see_their_own_and_admins_answer() {
    let app = TestApp::new().await;
    app.user("admin", true).await;
    app.user("casey", false).await;
    app.user("robin", false).await;

    app.login("casey").await;
    submit(&app, "Example Game A", "Linux, please").await;
    let (_, page) = app.get_text("/requests").await;
    assert!(page.contains("Example Game A"), "{page}");
    assert!(page.contains("Linux, please"), "{page}");
    app.logout().await;

    app.login("robin").await;
    submit(&app, "Example Game B", "").await;
    let (_, page) = app.get_text("/requests").await;
    assert!(page.contains("Example Game B"), "{page}");
    assert!(!page.contains("Example Game A"), "{page}");
    app.logout().await;

    app.login("admin").await;
    let (status, page) = app.get_text("/admin/requests").await;
    assert_eq!(status, Status::Ok);
    for text in ["Example Game A", "Example Game B", "casey", "robin"] {
        assert!(page.contains(text), "{text}: {page}");
    }

    let id = first_id(&app).await;
    let uri = format!("/admin/requests/{id}/status");
    let response = app.post_form(&uri, &[("status", "added")]).await;
    assert_eq!(location(&response), "/admin/requests");
    let (_, open) = app.get_text("/admin/requests").await;
    assert!(!open.contains("Example Game A"), "{open}");
    let (_, added) = app.get_text("/admin/requests?status=added").await;
    assert!(added.contains("Example Game A"), "{added}");

    let response = app.post_form(&uri, &[("status", "other")]).await;
    assert_eq!(response.status(), Status::BadRequest);
    assert_eq!(stored(&app).await[0].1, "added");

    app.post_form(&uri, &[("status", "declined")]).await;
    app.logout().await;
    app.login("casey").await;
    let (_, page) = app.get_text("/requests").await;
    assert!(page.contains(">declined</span>"), "{page}");
    app.logout().await;

    app.login("admin").await;
    let response = app
        .post_form(&format!("/admin/requests/{id}/delete"), &[])
        .await;
    assert_eq!(location(&response), "/admin/requests");
    assert_eq!(stored(&app).await.len(), 1);
    let response = app.post_form(&uri, &[("status", "open")]).await;
    assert_eq!(response.status(), Status::NotFound);
}

#[rocket::async_test]
async fn players_and_visitors_cannot_manage_requests() {
    let app = TestApp::new().await;
    app.user("casey", false).await;
    let robin = app.user("robin", false).await;
    requests::create(&app.pool, &robin.id, "Example Game", "")
        .await
        .unwrap();
    let id = first_id(&app).await;
    let status_uri = format!("/admin/requests/{id}/status");
    let delete_uri = format!("/admin/requests/{id}/delete");

    // Signed out: sent to the login page, nothing changes.
    for uri in ["/requests", "/admin/requests"] {
        let response = app.client.get(uri).dispatch().await;
        assert!(location(&response).starts_with("/login"), "{uri}");
    }
    app.post_form("/requests", &[("title", "Anonymous"), ("note", "")])
        .await;
    app.post_form(&status_uri, &[("status", "declined")]).await;
    app.post_form(&delete_uri, &[]).await;

    app.login("casey").await;
    let (status, _) = app.get_text("/admin/requests").await;
    assert_eq!(status, Status::Forbidden);
    let response = app.post_form(&status_uri, &[("status", "declined")]).await;
    assert_eq!(response.status(), Status::Forbidden);
    let response = app.post_form(&delete_uri, &[]).await;
    assert_eq!(response.status(), Status::Forbidden);

    assert_eq!(
        stored(&app).await,
        [("Example Game".to_string(), "open".to_string())]
    );
}

#[rocket::async_test]
async fn input_is_escaped_and_limited() {
    let app = TestApp::new().await;
    app.user("admin", true).await;
    let casey = app.user("casey", false).await;
    app.login("casey").await;

    submit(&app, "<script>x</script>", "<img src=x>").await;
    let (_, own) = app.get_text("/requests").await;
    app.logout().await;
    app.login("admin").await;
    let (_, all) = app.get_text("/admin/requests").await;
    for page in [own, all] {
        assert!(page.contains("&lt;script&gt;"), "{page}");
        assert!(!page.contains("<script>"), "{page}");
        assert!(!page.contains("<img src=x>"), "{page}");
    }
    app.logout().await;
    app.login("casey").await;

    submit(&app, "  ", "").await;
    submit(&app, &"a".repeat(requests::MAX_TITLE + 1), "").await;
    submit(&app, "Long note", &"a".repeat(requests::MAX_NOTE + 1)).await;
    assert_eq!(stored(&app).await.len(), 1);

    for number in 1..requests::MAX_OPEN {
        submit(&app, &format!("Example {number}"), "").await;
    }
    submit(&app, "One too many", "").await;
    assert_eq!(
        requests::open_count(&app.pool, &casey.id).await.unwrap(),
        requests::MAX_OPEN
    );
    let (_, page) = app.get_text("/requests").await;
    assert!(!page.contains("action=\"/requests\""), "{page}");

    // The limit is per player, and answered requests don't count.
    let robin = app.user("robin", false).await;
    requests::create(&app.pool, &robin.id, "Example Game", "")
        .await
        .unwrap();
    let id = first_id(&app).await;
    requests::set_status(&app.pool, &id, requests::Status::Added)
        .await
        .unwrap();
    submit(&app, "Room again", "").await;
    assert_eq!(
        requests::open_count(&app.pool, &casey.id).await.unwrap(),
        requests::MAX_OPEN
    );
}

#[rocket::async_test]
async fn requests_follow_their_user_through_the_trash() {
    let app = TestApp::new().await;
    app.user("admin", true).await;
    let casey = app.user("casey", false).await;
    requests::create(&app.pool, &casey.id, "Example Game", "")
        .await
        .unwrap();
    app.login("admin").await;

    auth::trash::trash_user(&app.pool, &casey.id).await.unwrap();
    let (_, page) = app.get_text("/admin/requests").await;
    assert!(!page.contains("Example Game"), "{page}");

    auth::trash::restore_user(&app.pool, &casey.id)
        .await
        .unwrap();
    let (_, page) = app.get_text("/admin/requests").await;
    assert!(page.contains("Example Game"), "{page}");

    auth::trash::trash_user(&app.pool, &casey.id).await.unwrap();
    auth::trash::purge_user(&app.pool, &casey.id).await.unwrap();
    assert!(stored(&app).await.is_empty());
}
