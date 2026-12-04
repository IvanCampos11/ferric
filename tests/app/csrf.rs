//! Form submissions from other sites (or other apps on the same domain)
//! are refused.

use rocket::http::{ContentType, Header, Status};

use super::{form_encode, TestApp};

async fn promote(app: &TestApp, id: &str, headers: &[(&'static str, &'static str)]) -> Status {
    let mut request = app
        .client
        .post(format!("/admin/users/{id}/promote"))
        .header(ContentType::Form)
        .body(form_encode(&[]));
    for (name, value) in headers {
        request = request.header(Header::new(*name, *value));
    }
    request.dispatch().await.status()
}

async fn is_admin(app: &TestApp, id: &str) -> bool {
    ferric::auth::find_user(&app.pool, id)
        .await
        .unwrap()
        .unwrap()
        .is_admin
}

#[rocket::async_test]
async fn cross_site_forms_are_refused() {
    let app = TestApp::new().await;
    app.user("admin", true).await;
    let target = app.user("member", false).await;
    app.login("admin").await;

    for headers in [
        vec![("Sec-Fetch-Site", "same-site")],
        vec![("Sec-Fetch-Site", "cross-site")],
        vec![("Origin", "https://evil.example.com")],
        vec![("Origin", "null")],
    ] {
        assert_eq!(
            promote(&app, &target.id, &headers).await,
            Status::Forbidden,
            "{headers:?}"
        );
        assert!(!is_admin(&app, &target.id).await);
    }

    // The same request from Ferric's own pages goes through.
    assert_eq!(
        promote(&app, &target.id, &[("Sec-Fetch-Site", "same-origin")]).await,
        Status::SeeOther
    );
    assert!(is_admin(&app, &target.id).await);
    assert_eq!(
        promote(&app, &target.id, &[("Origin", "http://localhost:8080")]).await,
        Status::SeeOther,
        "Origin matching public_url"
    );
}
