use async_trait::async_trait;

use crate::core::error::AppError;

use super::model::{Game, NewGame};

#[async_trait]
pub trait GameRepository: Send + Sync {
    async fn create(&self, new_game: NewGame) -> Result<Game, AppError>;

    async fn find_by_id(&self, game_id: &str) -> Result<Option<Game>, AppError>;

    async fn find_by_slug(&self, slug: &str) -> Result<Option<Game>, AppError>;

    async fn list(&self) -> Result<Vec<Game>, AppError>;
}
