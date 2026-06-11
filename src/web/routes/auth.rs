use rocket::http::Status;
use rocket::post;
use rocket::serde::json::Json;
use rocket::State;
use secrecy::SecretString;

use crate::core::services::{AuthService, AuthenticateUserOutcome};
use crate::web::auth::{AuthState, CurrentUser};
use crate::web::dto::auth::{
    AccessTokenDto, AuthenticatedUserDto, LoginRequest, LoginResponse, LogoutResponse, MeResponse,
};
use crate::web::errors::{ApiError, ApiResult};

#[post("/auth/login", format = "json", data = "<request>")]
pub async fn post_login(
    auth_service: &State<AuthService>,
    auth_state: &State<AuthState>,
    request: Json<LoginRequest>,
) -> ApiResult<Json<LoginResponse>> {
    let request = request.into_inner();
    let username = request.username;
    let password = SecretString::from(request.password);

    let outcome = auth_service.authenticate_user(&username, password).await?;

    match outcome {
        AuthenticateUserOutcome::Authenticated(authenticated_user) => {
            let user = authenticated_user.user;
            let access_token = auth_state.issue_access_token(&user.id)?;

            Ok(Json(LoginResponse {
                user: AuthenticatedUserDto {
                    id: user.id,
                    username: user.username,
                    display_name: user.display_name,
                },
                token: AccessTokenDto {
                    access_token,
                    token_type: "Bearer",
                    expires_in_seconds: auth_state.access_token_ttl_seconds(),
                },
            }))
        }
        AuthenticateUserOutcome::InvalidCredentials => Err(ApiError::new(
            Status::Unauthorized,
            "invalid_credentials",
            "Invalid username or password.",
        )),
        AuthenticateUserOutcome::DisabledAccount => Err(ApiError::new(
            Status::Forbidden,
            "account_disabled",
            "This account is disabled.",
        )),
    }
}

#[post("/auth/logout")]
pub fn post_logout(
    auth_state: &State<AuthState>,
    current_user: CurrentUser,
) -> ApiResult<Json<LogoutResponse>> {
    auth_state.revoke_token_id(current_user.token_id(), current_user.expires_at());

    Ok(Json(LogoutResponse { logged_out: true }))
}

#[rocket::get("/auth/me")]
pub fn get_me(current_user: CurrentUser) -> ApiResult<Json<MeResponse>> {
    Ok(Json(MeResponse {
        user: AuthenticatedUserDto {
            id: current_user.id.clone(),
            username: current_user.username.clone(),
            display_name: current_user.display_name.clone(),
        },
    }))
}

#[cfg(test)]
mod tests {
    use rocket::http::{ContentType, Header, Status};
    use rocket::local::asynchronous::Client;
    use secrecy::SecretString;
    use serde_json::Value;
    use sqlx::sqlite::SqlitePoolOptions;

    use crate::config::{AppConfig, AuthConfig, DatabaseConfig, EnvironmentMode, ServerConfig};
    use crate::core::services::PasswordHasher;
    use crate::core::users::{NewUser, UserRepository};
    use crate::integrations::auth::Argon2PasswordHasher;
    use crate::integrations::sqlite::migrations;
    use crate::integrations::sqlite::users_repo::SqliteUserRepository;

    async fn build_test_client(access_token_ttl_seconds: i64) -> Client {
        let database = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite database should be created");

        migrations::run(&database)
            .await
            .expect("migrations should run for web auth tests");

        let repository = SqliteUserRepository::new(database.clone());
        let password_hasher = Argon2PasswordHasher::new();
        let password_hash = password_hasher
            .hash_password(SecretString::from("correct-password".to_string()))
            .await
            .expect("password hash should be created for tests");

        repository
            .create(NewUser {
                id: "user_1".to_string(),
                username: "alice".to_string(),
                display_name: "Alice".to_string(),
                password_hash,
            })
            .await
            .expect("test user should be inserted");

        let app = crate::web::build_app(
            &AppConfig {
                server: ServerConfig {
                    host: "127.0.0.1".to_string(),
                    port: 8080,
                },
                database: DatabaseConfig {
                    url: "sqlite::memory:".to_string(),
                },
                auth: AuthConfig {
                    token_secret: "test-token-secret".to_string(),
                    access_token_ttl_seconds,
                },
                environment: EnvironmentMode::Test,
            },
            database,
        );

        Client::tracked(app)
            .await
            .expect("rocket client should be created")
    }

    #[rocket::async_test]
    async fn login_issues_token_and_me_resolves_current_user() {
        let client = build_test_client(3600).await;

        let login_response = client
            .post("/auth/login")
            .header(ContentType::JSON)
            .body(r#"{"username":"alice","password":"correct-password"}"#)
            .dispatch()
            .await;

        assert_eq!(login_response.status(), Status::Ok);

        let login_body = login_response
            .into_string()
            .await
            .expect("login response body should exist");
        let login_json: Value =
            serde_json::from_str(&login_body).expect("login response should be valid json");
        let token = login_json["token"]["access_token"]
            .as_str()
            .expect("login response should include access token")
            .to_string();

        let me_response = client
            .get("/auth/me")
            .header(Header::new("Authorization", format!("Bearer {token}")))
            .dispatch()
            .await;

        assert_eq!(me_response.status(), Status::Ok);

        let me_body = me_response
            .into_string()
            .await
            .expect("me response body should exist");
        let me_json: Value =
            serde_json::from_str(&me_body).expect("me response should be valid json");

        assert_eq!(me_json["user"]["id"], "user_1");
        assert_eq!(me_json["user"]["username"], "alice");
    }

    #[rocket::async_test]
    async fn me_requires_bearer_token() {
        let client = build_test_client(3600).await;

        let response = client.get("/auth/me").dispatch().await;

        assert_eq!(response.status(), Status::Unauthorized);
    }

    #[rocket::async_test]
    async fn me_rejects_invalid_bearer_token() {
        let client = build_test_client(3600).await;

        let response = client
            .get("/auth/me")
            .header(Header::new("Authorization", "Bearer not-a-valid-token"))
            .dispatch()
            .await;

        assert_eq!(response.status(), Status::Unauthorized);
    }

    #[rocket::async_test]
    async fn logout_revokes_token_for_future_requests() {
        let client = build_test_client(3600).await;

        let login_response = client
            .post("/auth/login")
            .header(ContentType::JSON)
            .body(r#"{"username":"alice","password":"correct-password"}"#)
            .dispatch()
            .await;
        assert_eq!(login_response.status(), Status::Ok);

        let login_body = login_response
            .into_string()
            .await
            .expect("login response body should exist");
        let login_json: Value =
            serde_json::from_str(&login_body).expect("login response should be valid json");
        let token = login_json["token"]["access_token"]
            .as_str()
            .expect("login response should include access token")
            .to_string();

        let logout_response = client
            .post("/auth/logout")
            .header(Header::new("Authorization", format!("Bearer {token}")))
            .dispatch()
            .await;
        assert_eq!(logout_response.status(), Status::Ok);

        let me_after_logout = client
            .get("/auth/me")
            .header(Header::new("Authorization", format!("Bearer {token}")))
            .dispatch()
            .await;

        assert_eq!(me_after_logout.status(), Status::Unauthorized);
    }

    #[rocket::async_test]
    async fn me_rejects_expired_token() {
        let client = build_test_client(-1).await;

        let login_response = client
            .post("/auth/login")
            .header(ContentType::JSON)
            .body(r#"{"username":"alice","password":"correct-password"}"#)
            .dispatch()
            .await;
        assert_eq!(login_response.status(), Status::Ok);

        let login_body = login_response
            .into_string()
            .await
            .expect("login response body should exist");
        let login_json: Value =
            serde_json::from_str(&login_body).expect("login response should be valid json");
        let token = login_json["token"]["access_token"]
            .as_str()
            .expect("login response should include access token")
            .to_string();

        let response = client
            .get("/auth/me")
            .header(Header::new("Authorization", format!("Bearer {token}")))
            .dispatch()
            .await;

        assert_eq!(response.status(), Status::Unauthorized);
    }
}
