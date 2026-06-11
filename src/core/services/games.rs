use std::sync::Arc;

use uuid::Uuid;

use crate::core::error::AppError;
use crate::core::games::{model::normalize_slug, Game, GameId, GameRepository, NewGame};
use crate::core::users::UserId;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateGameInput {
    pub title: String,
    pub slug: Option<String>,
    pub description: Option<String>,
    pub created_by_user_id: UserId,
}

#[derive(Clone)]
pub struct GameService {
    game_repository: Arc<dyn GameRepository>,
}

impl GameService {
    pub fn new(game_repository: Arc<dyn GameRepository>) -> Self {
        Self { game_repository }
    }

    pub async fn create_game(&self, input: CreateGameInput) -> Result<Game, AppError> {
        let raw_slug = input
            .slug
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| input.title.clone());

        let new_game = NewGame::new(
            generate_game_id(),
            input.title,
            raw_slug,
            input.description,
            input.created_by_user_id,
        )?;

        if self
            .game_repository
            .find_by_slug(&new_game.slug)
            .await?
            .is_some()
        {
            return Err(AppError::BadRequest(
                "game slug already exists".to_string(),
            ));
        }

        self.game_repository.create(new_game).await
    }

    pub async fn get_game_by_id(&self, game_id: &str) -> Result<Game, AppError> {
        if game_id.trim().is_empty() {
            return Err(AppError::BadRequest("game id cannot be empty".to_string()));
        }

        self.game_repository
            .find_by_id(game_id)
            .await?
            .ok_or(AppError::NotFound)
    }

    pub async fn get_game_by_slug(&self, slug: &str) -> Result<Game, AppError> {
        let normalized_slug = normalize_slug(slug)?;

        self.game_repository
            .find_by_slug(&normalized_slug)
            .await?
            .ok_or(AppError::NotFound)
    }

    pub async fn list_games(&self) -> Result<Vec<Game>, AppError> {
        self.game_repository.list().await
    }
}

fn generate_game_id() -> GameId {
    format!("game_{}", Uuid::new_v4())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::{CreateGameInput, GameService};
    use crate::core::error::AppError;
    use crate::core::games::{Game, GameRepository, NewGame};
    use async_trait::async_trait;
    use time::OffsetDateTime;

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

    #[rocket::async_test]
    async fn create_game_uses_title_as_slug_when_slug_is_missing() {
        let repository = Arc::new(FakeGameRepository::new(vec![]));
        let service = GameService::new(repository);

        let created = service
            .create_game(CreateGameInput {
                title: "My   New_Game".to_string(),
                slug: None,
                description: Some("  Test description  ".to_string()),
                created_by_user_id: "user_1".to_string(),
            })
            .await
            .expect("game should be created");

        assert!(created.id.starts_with("game_"));
        assert_eq!(created.slug, "my-new-game");
        assert_eq!(created.description.as_deref(), Some("Test description"));
        assert_eq!(created.created_by_user_id, "user_1");
    }

    #[rocket::async_test]
    async fn create_game_rejects_duplicate_slug() {
        let repository = Arc::new(FakeGameRepository::new(vec![game(
            "game_1",
            "First",
            "my-game",
            "user_1",
        )]));
        let service = GameService::new(repository);

        let result = service
            .create_game(CreateGameInput {
                title: "Second".to_string(),
                slug: Some(" my_game ".to_string()),
                description: None,
                created_by_user_id: "user_1".to_string(),
            })
            .await;

        assert!(matches!(result, Err(AppError::BadRequest(_))));
    }

    #[rocket::async_test]
    async fn get_game_by_slug_normalizes_input() {
        let repository = Arc::new(FakeGameRepository::new(vec![game(
            "game_1",
            "First",
            "my-game",
            "user_1",
        )]));
        let service = GameService::new(repository);

        let found = service
            .get_game_by_slug("  My__Game ")
            .await
            .expect("game should be found by normalized slug");

        assert_eq!(found.id, "game_1");
    }

    #[rocket::async_test]
    async fn get_game_by_id_returns_not_found_when_missing() {
        let repository = Arc::new(FakeGameRepository::new(vec![]));
        let service = GameService::new(repository);

        let result = service.get_game_by_id("missing").await;

        assert!(matches!(result, Err(AppError::NotFound)));
    }

    #[rocket::async_test]
    async fn list_games_returns_repository_values() {
        let repository = Arc::new(FakeGameRepository::new(vec![
            game("game_1", "First", "first", "user_1"),
            game("game_2", "Second", "second", "user_2"),
        ]));
        let service = GameService::new(repository);

        let games = service.list_games().await.expect("list should succeed");

        assert_eq!(games.len(), 2);
    }
}
