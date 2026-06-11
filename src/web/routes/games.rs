use rocket::get;
use rocket::serde::json::Json;
use rocket::State;

use crate::core::services::GameService;
use crate::web::dto::games::GameDto;
use crate::web::errors::ApiResult;

#[get("/games")]
pub async fn get_games(game_service: &State<GameService>) -> ApiResult<Json<Vec<GameDto>>> {
    let games = game_service.list_games().await?;
    Ok(Json(games.into_iter().map(GameDto::from).collect()))
}

#[get("/games/<game_id>")]
pub async fn get_game_by_id(
    game_service: &State<GameService>,
    game_id: &str,
) -> ApiResult<Json<GameDto>> {
    let game = game_service.get_game_by_id(game_id).await?;
    Ok(Json(GameDto::from(game)))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use rocket::http::Status;
    use rocket::local::asynchronous::Client;
    use sqlx::sqlite::SqlitePoolOptions;
    use time::OffsetDateTime;

    use super::{get_game_by_id, get_games};
    use crate::core::error::AppError;
    use crate::core::games::{Game, GameRepository, NewGame};
    use crate::core::services::GameService;
    use crate::integrations::sqlite::migrations;

    struct FakeGameRepository {
        games: Mutex<Vec<Game>>,
    }

    impl FakeGameRepository {
        fn new(initial_games: Vec<Game>) -> Self {
            Self {
                games: Mutex::new(initial_games),
            }
        }

        fn lock_games(&self) -> Result<std::sync::MutexGuard<'_, Vec<Game>>, AppError> {
            self.games
                .lock()
                .map_err(|_| AppError::Internal("fake game repository mutex poisoned".to_string()))
        }
    }

    #[async_trait]
    impl GameRepository for FakeGameRepository {
        async fn create(&self, new_game: NewGame) -> Result<Game, AppError> {
            let game = Game {
                id: new_game.id,
                title: new_game.title,
                slug: new_game.slug,
                description: new_game.description,
                created_by_user_id: new_game.created_by_user_id,
                created_at: OffsetDateTime::now_utc(),
                updated_at: OffsetDateTime::now_utc(),
                archived_at: None,
            };

            let mut games = self.lock_games()?;
            games.push(game.clone());

            Ok(game)
        }

        async fn find_by_id(&self, game_id: &str) -> Result<Option<Game>, AppError> {
            let games = self.lock_games()?;
            Ok(games.iter().find(|game| game.id == game_id).cloned())
        }

        async fn find_by_slug(&self, slug: &str) -> Result<Option<Game>, AppError> {
            let games = self.lock_games()?;
            Ok(games.iter().find(|game| game.slug == slug).cloned())
        }

        async fn list(&self) -> Result<Vec<Game>, AppError> {
            let games = self.lock_games()?;
            Ok(games.clone())
        }
    }

    fn game(id: &str, title: &str, slug: &str, created_by_user_id: &str) -> Game {
        Game {
            id: id.to_string(),
            title: title.to_string(),
            slug: slug.to_string(),
            description: None,
            created_by_user_id: created_by_user_id.to_string(),
            created_at: OffsetDateTime::now_utc(),
            updated_at: OffsetDateTime::now_utc(),
            archived_at: None,
        }
    }

    async fn build_test_client_with_repository(repository: Arc<dyn GameRepository>) -> Client {
        let database = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite database should be created");

        migrations::run(&database)
            .await
            .expect("migrations should run for web game tests");

        sqlx::query(
            "INSERT INTO users (id, username, display_name, password_hash) VALUES (?, ?, ?, ?)",
        )
        .bind("user_1")
        .bind("owner")
        .bind("Owner")
        .bind("hash")
        .execute(&database)
        .await
        .expect("seed user should be created for foreign key references");

        let game_service = GameService::new(repository);

        let app = rocket::custom(
            rocket::Config::figment()
                .merge(("address", "127.0.0.1"))
                .merge(("port", 8080))
                .merge(("cli_colors", false)),
        )
        .manage(database)
        .manage(game_service)
        .mount("/", rocket::routes![get_games, get_game_by_id]);

        Client::tracked(app)
            .await
            .expect("rocket client should be created")
    }

    #[rocket::async_test]
    async fn get_games_returns_list_of_game_dtos() {
        let client = build_test_client_with_repository(Arc::new(FakeGameRepository::new(vec![
            game("game_1", "First", "first", "user_1"),
            game("game_2", "Second", "second", "user_1"),
        ])))
        .await;

        let response = client.get("/games").dispatch().await;
        assert_eq!(response.status(), Status::Ok);

        let body = response.into_string().await.expect("response body should exist");
        let json: serde_json::Value = serde_json::from_str(&body).expect("response should be json");

        assert_eq!(json.as_array().expect("list should be an array").len(), 2);
        assert_eq!(json[0]["id"], "game_1");
    }

    #[rocket::async_test]
    async fn get_game_by_id_returns_single_game_dto() {
        let client = build_test_client_with_repository(Arc::new(FakeGameRepository::new(vec![
            game("game_1", "First", "first", "user_1"),
        ])))
        .await;

        let response = client.get("/games/game_1").dispatch().await;
        assert_eq!(response.status(), Status::Ok);

        let body = response.into_string().await.expect("response body should exist");
        let json: serde_json::Value = serde_json::from_str(&body).expect("response should be json");

        assert_eq!(json["id"], "game_1");
        assert_eq!(json["title"], "First");
    }

    #[rocket::async_test]
    async fn get_game_by_id_returns_not_found_for_missing_game() {
        let client = build_test_client_with_repository(Arc::new(FakeGameRepository::new(vec![])))
            .await;

        let response = client.get("/games/missing").dispatch().await;
        assert_eq!(response.status(), Status::NotFound);
    }
}
