use async_trait::async_trait;
use sqlx::{FromRow, SqlitePool};
use time::OffsetDateTime;

use crate::core::error::AppError;
use crate::core::users::{NewUser, User, UserRepository};

#[derive(Clone)]
pub struct SqliteUserRepository {
    pool: SqlitePool,
}

impl SqliteUserRepository {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

#[derive(Debug, FromRow)]
struct UserRow {
    id: String,
    username: String,
    display_name: String,
    password_hash: String,
    created_at: OffsetDateTime,
    disabled_at: Option<OffsetDateTime>,
}

impl From<UserRow> for User {
    fn from(value: UserRow) -> Self {
        Self {
            id: value.id,
            username: value.username,
            display_name: value.display_name,
            password_hash: value.password_hash,
            created_at: value.created_at,
            disabled_at: value.disabled_at,
        }
    }
}

#[async_trait]
impl UserRepository for SqliteUserRepository {
    async fn create(&self, new_user: NewUser) -> Result<User, AppError> {
        sqlx::query(
            "INSERT INTO users (id, username, display_name, password_hash) VALUES (?, ?, ?, ?)",
        )
        .bind(&new_user.id)
        .bind(&new_user.username)
        .bind(&new_user.display_name)
        .bind(&new_user.password_hash)
        .execute(&self.pool)
        .await?;

        self.find_by_id(&new_user.id).await?.ok_or_else(|| {
            AppError::Internal("created user was not found after insert".to_string())
        })
    }

    async fn find_by_id(&self, user_id: &str) -> Result<Option<User>, AppError> {
        let row = sqlx::query_as::<_, UserRow>(
			"SELECT id, username, display_name, password_hash, created_at, disabled_at FROM users WHERE id = ?",
		)
		.bind(user_id)
		.fetch_optional(&self.pool)
		.await?;

        Ok(row.map(User::from))
    }

    async fn find_by_username(&self, username: &str) -> Result<Option<User>, AppError> {
        let row = sqlx::query_as::<_, UserRow>(
			"SELECT id, username, display_name, password_hash, created_at, disabled_at FROM users WHERE username = ?",
		)
		.bind(username)
		.fetch_optional(&self.pool)
		.await?;

        Ok(row.map(User::from))
    }
}

#[cfg(test)]
mod tests {
    use sqlx::sqlite::SqlitePoolOptions;

    use super::SqliteUserRepository;
    use crate::core::users::{NewUser, UserRepository};
    use crate::integrations::sqlite::migrations;

    async fn setup_repository() -> SqliteUserRepository {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite pool should be created");

        migrations::run(&pool)
            .await
            .expect("sqlite migrations should run in tests");

        SqliteUserRepository::new(pool)
    }

    #[rocket::async_test]
    async fn create_and_find_by_id_roundtrip() {
        let repository = setup_repository().await;

        let created = repository
            .create(NewUser {
                id: "user_1".to_string(),
                username: "alice".to_string(),
                display_name: "Alice".to_string(),
                password_hash: "hash-1".to_string(),
            })
            .await
            .expect("user should be created");

        assert_eq!(created.id, "user_1");
        assert_eq!(created.username, "alice");
        assert_eq!(created.display_name, "Alice");
        assert_eq!(created.password_hash, "hash-1");
        assert!(created.disabled_at.is_none());

        let fetched = repository
            .find_by_id("user_1")
            .await
            .expect("query by id should succeed")
            .expect("user should exist");

        assert_eq!(fetched, created);
    }

    #[rocket::async_test]
    async fn find_by_username_returns_matching_user() {
        let repository = setup_repository().await;

        repository
            .create(NewUser {
                id: "user_2".to_string(),
                username: "bob".to_string(),
                display_name: "Bob".to_string(),
                password_hash: "hash-2".to_string(),
            })
            .await
            .expect("user should be created");

        let found = repository
            .find_by_username("bob")
            .await
            .expect("query by username should succeed")
            .expect("user should exist");
        assert_eq!(found.id, "user_2");

        let missing = repository
            .find_by_username("missing")
            .await
            .expect("query by username should succeed for missing values");
        assert!(missing.is_none());
    }
}
