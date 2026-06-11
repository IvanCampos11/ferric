use crate::config::AppConfig;
use crate::core::services::{AuthService, PasswordHasher};
use crate::core::services::{GameService};
use crate::core::users::UserRepository;
use crate::integrations::auth::{Argon2PasswordHasher, AuthTokenManager};
use crate::integrations::sqlite::games_repo::SqliteGameRepository;
use crate::integrations::sqlite::users_repo::SqliteUserRepository;
use rocket::figment::Figment;
use rocket::Build;
use rocket::Rocket;
use sqlx::SqlitePool;
use std::sync::Arc;

pub mod auth;
pub mod dto;
pub mod errors;
pub mod routes;

pub fn build_app(config: &AppConfig, database: SqlitePool) -> Rocket<Build> {
    let user_repository: Arc<dyn UserRepository> =
        Arc::new(SqliteUserRepository::new(database.clone()));
    let game_repository: Arc<dyn crate::core::games::GameRepository> =
        Arc::new(SqliteGameRepository::new(database.clone()));
    let password_hasher: Arc<dyn PasswordHasher> = Arc::new(Argon2PasswordHasher::new());
    let token_manager = AuthTokenManager::new(
        &config.auth.token_secret,
        config.auth.access_token_ttl_seconds,
    );
    let auth_service = AuthService::new(Arc::clone(&user_repository), password_hasher);
    let game_service = GameService::new(game_repository);
    let auth_state = auth::AuthState::new(user_repository, token_manager);

    let figment: Figment = rocket::Config::figment()
        .merge(("address", config.server.host.clone()))
        .merge(("port", config.server.port))
        .merge(("cli_colors", false));

    rocket::custom(figment)
        .manage(database)
        .manage(auth_service)
        .manage(game_service)
        .manage(auth_state)
        .mount("/", routes::routes())
}

pub async fn launch(app: Rocket<Build>) -> Result<(), rocket::Error> {
    app.launch().await?;
    Ok(())
}
