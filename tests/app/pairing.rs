use rocket::http::Status;
use serde_json::json;

use super::{location, TestApp};

#[rocket::async_test]
async fn device_pairing_flow() {
    let app = TestApp::new().await;
    app.user("dana", false).await;

    let (status, started) = app
        .api_post(
            "/api/v1/client/pair/start",
            None,
            json!({ "name": "Steam Deck", "platform": "linux" }),
        )
        .await;
    assert_eq!(status, Status::Ok);
    let code = started["user_code"].as_str().unwrap().to_string();
    let poll = json!({ "poll_token": started["poll_token"] });
    assert!(started["verification_url"]
        .as_str()
        .unwrap()
        .ends_with("/device"));

    let (_, polled) = app
        .api_post("/api/v1/client/pair/poll", None, poll.clone())
        .await;
    assert_eq!(polled["status"], "pending");

    // The user enters the code (lower-case, no dash is fine) and approves.
    app.login("dana").await;
    let lowered = code.replace('-', "").to_lowercase();
    let response = app.post_form("/device", &[("code", &lowered)]).await;
    assert!(location(&response).starts_with("/device/confirm?code="));
    let (status, body) = app.get_text(&location(&response)).await;
    assert_eq!(status, Status::Ok);
    assert!(body.contains("Steam Deck"));
    let response = app.post_form("/device/approve", &[("code", &code)]).await;
    assert_eq!(location(&response), "/account");

    let (_, polled) = app
        .api_post("/api/v1/client/pair/poll", None, poll.clone())
        .await;
    assert_eq!(polled["status"], "approved");
    let token = polled["token"].as_str().unwrap().to_string();

    // The token is handed out exactly once.
    let (status, _) = app.api_post("/api/v1/client/pair/poll", None, poll).await;
    assert_eq!(status, Status::NotFound);

    let (status, me) = app.api_get("/api/v1/client/me", &token).await;
    assert_eq!(status, Status::Ok);
    assert_eq!(me["user"]["username"], "dana");
    assert_eq!(me["server"]["api_version"], 1);
    assert!(me["server"]["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("library")));
    let client_id = me["client"]["id"].as_str().unwrap().to_string();

    // Revoking from the account page kills the token.
    let (_, account) = app.get_text("/account").await;
    assert!(account.contains("Steam Deck"));
    app.post_form(&format!("/account/clients/{client_id}/revoke"), &[])
        .await;
    let (status, body) = app.api_get("/api/v1/client/me", &token).await;
    assert_eq!(status, Status::Unauthorized);
    assert_eq!(body["error"], "unauthorized");
}

#[rocket::async_test]
async fn api_ignores_browser_cookies() {
    let app = TestApp::new().await;
    app.user("erin", false).await;
    app.login("erin").await;
    let response = app.client.get("/api/v1/client/me").dispatch().await;
    assert_eq!(response.status(), Status::Unauthorized);
}

#[rocket::async_test]
async fn rejects_bad_pairing_input() {
    let app = TestApp::new().await;
    let (status, body) = app
        .api_post(
            "/api/v1/client/pair/start",
            None,
            json!({ "name": "x", "platform": "amiga" }),
        )
        .await;
    assert_eq!(status, Status::BadRequest);
    assert_eq!(body["error"], "bad_request");

    app.user("fred", false).await;
    app.login("fred").await;
    let (status, page) = app.get_text("/device?code=ABCD-EFGH").await;
    assert_eq!(status, Status::Ok);
    assert!(page.contains("ABCD-EFGH"));
    let response = app.post_form("/device", &[("code", "ZZZZ-ZZZZ")]).await;
    assert_eq!(location(&response), "/device");
}

#[rocket::async_test]
async fn client_can_sign_itself_out() {
    let app = TestApp::new().await;
    app.user("gina", false).await;
    app.login("gina").await;
    let token = app.pair_client("Laptop").await;
    let (status, _) = app
        .api_post("/api/v1/client/sign-out", Some(&token), json!({}))
        .await;
    assert_eq!(status, Status::NoContent);
    let (status, _) = app.api_get("/api/v1/client/me", &token).await;
    assert_eq!(status, Status::Unauthorized);
}

#[rocket::async_test]
async fn server_info_needs_no_token() {
    let app = TestApp::new().await;
    let (status, body) = app.get_text("/api/v1/client/info").await;
    assert_eq!(status, Status::Ok);
    let info: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(info["server"], "ferric");
    assert_eq!(info["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(info["api_version"], 1);
    assert!(info["min_client_version"].is_string());
    let capabilities = info["capabilities"].as_array().unwrap();
    assert!(capabilities.contains(&json!("library")));
    assert!(capabilities.contains(&json!("cloud_saves")));
}

#[rocket::async_test]
async fn server_info_hides_switched_off_features() {
    let app = TestApp::with_config(|config| config.saves.enabled = false).await;
    let (_, body) = app.get_text("/api/v1/client/info").await;
    let info: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(!info["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("cloud_saves")));
}
