use rocket::http::Status;

use super::{location, TestApp, PASSWORD};

#[rocket::async_test]
async fn pages_require_login_and_redirect_back() {
    let app = TestApp::new().await;
    let response = app.client.get("/account").dispatch().await;
    assert_eq!(response.status(), Status::SeeOther);
    assert_eq!(location(&response), "/login?next=%2Faccount");

    let (status, body) = app.get_text("/login").await;
    assert_eq!(status, Status::Ok);
    assert!(body.contains("Sign in"));
}

#[rocket::async_test]
async fn login_logout_round_trip() {
    let app = TestApp::new().await;
    app.user("alice", false).await;

    let response = app
        .post_form(
            "/login",
            &[("username", "alice"), ("password", "wrong-password")],
        )
        .await;
    assert_eq!(location(&response), "/login");
    let (_, body) = app.get_text("/login").await;
    assert!(body.contains("Invalid username or password"));

    app.login("alice").await;
    let (status, body) = app.get_text("/").await;
    assert_eq!(status, Status::Ok);
    assert!(body.contains("Library"));

    app.logout().await;
    let response = app.client.get("/").dispatch().await;
    assert_eq!(response.status(), Status::SeeOther);
}

#[rocket::async_test]
async fn login_honours_safe_next_only() {
    let app = TestApp::new().await;
    app.user("alice", false).await;
    let response = app
        .post_form(
            "/login",
            &[
                ("username", "alice"),
                ("password", PASSWORD),
                ("next", "//evil.example"),
            ],
        )
        .await;
    assert_eq!(location(&response), "/");
}

#[rocket::async_test]
async fn invite_creates_account_once() {
    let app = TestApp::new().await;
    let token = ferric::auth::create_invite(&app.pool, None, false, 1)
        .await
        .unwrap();

    let (status, _) = app.get_text(&format!("/register?token={token}")).await;
    assert_eq!(status, Status::Ok);

    let response = app
        .post_form(
            "/register",
            &[
                ("token", &token),
                ("username", "bob"),
                ("display_name", "Bobby"),
                ("password", PASSWORD),
                ("password_confirm", PASSWORD),
            ],
        )
        .await;
    assert_eq!(location(&response), "/");
    let (status, body) = app.get_text("/").await;
    assert_eq!(status, Status::Ok);
    assert!(body.contains("Bobby"));

    // The invite is spent.
    let (status, _) = app.get_text(&format!("/register?token={token}")).await;
    assert_eq!(status, Status::BadRequest);
    let bob = ferric::auth::find_user_by_username(&app.pool, "bob")
        .await
        .unwrap()
        .unwrap();
    assert!(!bob.is_admin);
}

#[rocket::async_test]
async fn admin_pages_are_admin_only() {
    let app = TestApp::new().await;
    app.user("member", false).await;
    app.login("member").await;
    let (status, _) = app.get_text("/admin").await;
    assert_eq!(status, Status::Forbidden);
    let response = app.post_form("/admin/invites", &[]).await;
    assert_eq!(response.status(), Status::Forbidden);
}

#[rocket::async_test]
async fn disabling_a_user_ends_their_session() {
    let app = TestApp::new().await;
    let user = app.user("carol", false).await;
    app.login("carol").await;
    ferric::auth::set_disabled(&app.pool, &user.id, true)
        .await
        .unwrap();
    let response = app.client.get("/").dispatch().await;
    assert_eq!(response.status(), Status::SeeOther);

    let response = app
        .post_form("/login", &[("username", "carol"), ("password", PASSWORD)])
        .await;
    assert_eq!(location(&response), "/login");
}

#[rocket::async_test]
async fn security_headers_are_set() {
    let app = TestApp::new().await;
    let response = app.client.get("/login").dispatch().await;
    let csp = response
        .headers()
        .get_one("Content-Security-Policy")
        .unwrap();
    assert!(csp.contains("frame-ancestors 'none'"));
    assert_eq!(response.headers().get_one("X-Frame-Options"), Some("DENY"));
}

#[rocket::async_test]
async fn admins_can_promote_and_demote_others_but_not_themselves() {
    let app = TestApp::new().await;
    let admin = app.user("root", true).await;
    let member = app.user("member", false).await;
    app.login("root").await;

    app.post_form(&format!("/admin/users/{}/promote", member.id), &[])
        .await;
    let promoted = ferric::auth::find_user(&app.pool, &member.id)
        .await
        .unwrap()
        .unwrap();
    assert!(promoted.is_admin);

    let response = app
        .post_form(&format!("/admin/users/{}/demote", admin.id), &[])
        .await;
    assert_eq!(location(&response), "/admin/users");
    let still = ferric::auth::find_user(&app.pool, &admin.id)
        .await
        .unwrap()
        .unwrap();
    assert!(still.is_admin, "admins can't demote themselves");

    app.post_form(&format!("/admin/users/{}/demote", member.id), &[])
        .await;
    let demoted = ferric::auth::find_user(&app.pool, &member.id)
        .await
        .unwrap()
        .unwrap();
    assert!(!demoted.is_admin);
}
