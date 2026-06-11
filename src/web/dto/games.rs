use serde::Serialize;

use crate::core::games::Game;

#[derive(Debug, Serialize)]
pub struct GameDto {
    pub id: String,
    pub title: String,
    pub slug: String,
    pub description: Option<String>,
    pub created_by_user_id: String,
    pub created_at: String,
    pub updated_at: String,
    pub archived_at: Option<String>,
}

impl From<Game> for GameDto {
    fn from(value: Game) -> Self {
        Self {
            id: value.id,
            title: value.title,
            slug: value.slug,
            description: value.description,
            created_by_user_id: value.created_by_user_id,
            created_at: value.created_at.to_string(),
            updated_at: value.updated_at.to_string(),
            archived_at: value.archived_at.map(|value| value.to_string()),
        }
    }
}
