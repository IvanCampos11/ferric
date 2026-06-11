use async_trait::async_trait;
use sqlx::{FromRow, SqlitePool};
use time::OffsetDateTime;

use crate::core::error::AppError;
use crate::core::games::{Game, GameRepository, NewGame};

#[derive(Clone)]
pub struct SqliteGameRepository {
    pool: SqlitePool,
}

impl SqliteGameRepository {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

#[derive(Debug, FromRow)]
struct GameRow {
    id: String,
    title: String,
    slug: String,
    description: Option<String>,
    created_by_user_id: String,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
    archived_at: Option<OffsetDateTime>,
}

impl From<GameRow> for Game {
    fn from(value: GameRow) -> Self {
        Self {
            id: value.id,
            title: value.title,
            slug: value.slug,
            description: value.description,
            created_by_user_id: value.created_by_user_id,
            created_at: value.created_at,
            updated_at: value.updated_at,
            archived_at: value.archived_at,
        }
    }
}

#[async_trait]
impl GameRepository for SqliteGameRepository {
    async fn create(&self, new_game: NewGame) -> Result<Game, AppError> {
        sqlx::query(
            "INSERT INTO games (id, title, slug, description, created_by_user_id) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(&new_game.id)
        .bind(&new_game.title)
        .bind(&new_game.slug)
        .bind(&new_game.description)
        .bind(&new_game.created_by_user_id)
        .execute(&self.pool)
        .await?;

        self.find_by_id(&new_game.id).await?.ok_or_else(|| {
            AppError::Internal("created game was not found after insert".to_string())
        })
    }

    async fn find_by_id(&self, game_id: &str) -> Result<Option<Game>, AppError> {
        let row = sqlx::query_as::<_, GameRow>(
            "SELECT id, title, slug, description, created_by_user_id, created_at, updated_at, archived_at FROM games WHERE id = ?",
        )
        .bind(game_id)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row.map(Game::from))
    }

    async fn find_by_slug(&self, slug: &str) -> Result<Option<Game>, AppError> {
        let row = sqlx::query_as::<_, GameRow>(
            "SELECT id, title, slug, description, created_by_user_id, created_at, updated_at, archived_at FROM games WHERE slug = ?",
        )
        .bind(slug)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row.map(Game::from))
    }

    async fn list(&self) -> Result<Vec<Game>, AppError> {
        let rows = sqlx::query_as::<_, GameRow>(
            "SELECT id, title, slug, description, created_by_user_id, created_at, updated_at, archived_at FROM games ORDER BY created_at DESC, id ASC",
        )
        .fetch_all(&self.pool)
        .await?;

        Ok(rows.into_iter().map(Game::from).collect())
    }
}

#[cfg(test)]
mod tests {
    use sqlx::sqlite::SqlitePoolOptions;

    use super::SqliteGameRepository;
    use crate::core::games::{GameRepository, NewGame};
    use crate::integrations::sqlite::migrations;

    async fn setup_repository() -> SqliteGameRepository {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite pool should be created");

        sqlx::query("PRAGMA foreign_keys = ON")
            .execute(&pool)
            .await
            .expect("foreign keys should be enabled in sqlite tests");

        migrations::run(&pool)
            .await
            .expect("sqlite migrations should run in tests");

        sqlx::query(
            "INSERT INTO users (id, username, display_name, password_hash) VALUES (?, ?, ?, ?)",
        )
        .bind("user_1")
        .bind("owner")
        .bind("Owner")
        .bind("hash")
        .execute(&pool)
        .await
        .expect("seed user should be created for foreign key references");

        SqliteGameRepository::new(pool)
    }

    #[rocket::async_test]
    async fn create_and_find_by_id_roundtrip() {
        let repository = setup_repository().await;

        let new_game = NewGame::new(
            "game_1".to_string(),
            "Game One".to_string(),
            "game-one".to_string(),
            Some("First game".to_string()),
            "user_1".to_string(),
        )
        .expect("new game should be valid");

        let created = repository
            .create(new_game)
            .await
            .expect("game should be created");

        assert_eq!(created.id, "game_1");
        assert_eq!(created.title, "Game One");
        assert_eq!(created.slug, "game-one");
        assert_eq!(created.description.as_deref(), Some("First game"));
        assert_eq!(created.created_by_user_id, "user_1");
        assert!(created.archived_at.is_none());

        let fetched = repository
            .find_by_id("game_1")
            .await
            .expect("query by id should succeed")
            .expect("game should exist");

        assert_eq!(fetched, created);
    }

    #[rocket::async_test]
    async fn find_by_slug_returns_matching_game() {
        let repository = setup_repository().await;

        let first = NewGame::new(
            "game_1".to_string(),
            "First".to_string(),
            "first".to_string(),
            None,
            "user_1".to_string(),
        )
        .expect("new game should be valid");

        let second = NewGame::new(
            "game_2".to_string(),
            "Second".to_string(),
            "second".to_string(),
            None,
            "user_1".to_string(),
        )
        .expect("new game should be valid");

        repository
            .create(first)
            .await
            .expect("first game should be created");
        repository
            .create(second)
            .await
            .expect("second game should be created");

        let found = repository
            .find_by_slug("second")
            .await
            .expect("query by slug should succeed")
            .expect("game should exist");
        assert_eq!(found.id, "game_2");

        let missing = repository
            .find_by_slug("missing")
            .await
            .expect("query by slug should succeed for missing values");
        assert!(missing.is_none());
    }

    #[rocket::async_test]
    async fn list_returns_all_games() {
        let repository = setup_repository().await;

        repository
            .create(
                NewGame::new(
                    "game_a".to_string(),
                    "A".to_string(),
                    "a".to_string(),
                    None,
                    "user_1".to_string(),
                )
                .expect("new game should be valid"),
            )
            .await
            .expect("first game should be created");

        repository
            .create(
                NewGame::new(
                    "game_b".to_string(),
                    "B".to_string(),
                    "b".to_string(),
                    None,
                    "user_1".to_string(),
                )
                .expect("new game should be valid"),
            )
            .await
            .expect("second game should be created");

        let games = repository.list().await.expect("list should succeed");

        assert_eq!(games.len(), 2);
        let ids: Vec<_> = games.into_iter().map(|game| game.id).collect();
        assert!(ids.contains(&"game_a".to_string()));
        assert!(ids.contains(&"game_b".to_string()));
    }
}
