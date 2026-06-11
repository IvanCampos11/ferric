use time::OffsetDateTime;

use crate::core::error::AppError;
use crate::core::users::UserId;

pub type GameId = String;
pub type GameSlug = String;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Game {
    pub id: GameId,
    pub title: String,
    pub slug: GameSlug,
    pub description: Option<String>,
    pub created_by_user_id: UserId,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
    pub archived_at: Option<OffsetDateTime>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewGame {
    pub id: GameId,
    pub title: String,
    pub slug: GameSlug,
    pub description: Option<String>,
    pub created_by_user_id: UserId,
}

impl NewGame {
    pub fn new(
        id: String,
        title: String,
        slug: String,
        description: Option<String>,
        created_by_user_id: UserId,
    ) -> Result<Self, AppError> {
        let title = normalize_title(&title)?;
        let slug = normalize_slug(&slug)?;
        let description = normalize_description(description);

        if id.trim().is_empty() {
            return Err(AppError::BadRequest("game id cannot be empty".to_string()));
        }

        if created_by_user_id.trim().is_empty() {
            return Err(AppError::BadRequest(
                "created_by_user_id cannot be empty".to_string(),
            ));
        }

        Ok(Self {
            id,
            title,
            slug,
            description,
            created_by_user_id,
        })
    }
}

impl Game {
    pub fn is_archived(&self) -> bool {
        self.archived_at.is_some()
    }
}

fn normalize_title(title: &str) -> Result<String, AppError> {
    let normalized = title.trim();
    if normalized.is_empty() {
        return Err(AppError::BadRequest(
            "game title cannot be empty".to_string(),
        ));
    }

    Ok(normalized.to_string())
}

fn normalize_description(description: Option<String>) -> Option<String> {
    description.and_then(|value| {
        let normalized = value.trim();
        if normalized.is_empty() {
            None
        } else {
            Some(normalized.to_string())
        }
    })
}

pub(crate) fn normalize_slug(slug: &str) -> Result<GameSlug, AppError> {
    let lowered = slug.trim().to_ascii_lowercase();
    if lowered.is_empty() {
        return Err(AppError::BadRequest(
            "game slug cannot be empty".to_string(),
        ));
    }

    let mut normalized = String::with_capacity(lowered.len());
    let mut last_was_dash = false;

    for character in lowered.chars() {
        let mapped = if character.is_ascii_alphanumeric() {
            Some(character)
        } else if character == '-' || character == '_' || character.is_ascii_whitespace() {
            Some('-')
        } else {
            None
        };

        let Some(mapped_character) = mapped else {
            continue;
        };

        if mapped_character == '-' {
            if normalized.is_empty() || last_was_dash {
                continue;
            }
            last_was_dash = true;
            normalized.push(mapped_character);
            continue;
        }

        last_was_dash = false;
        normalized.push(mapped_character);
    }

    while normalized.ends_with('-') {
        normalized.pop();
    }

    if normalized.is_empty() {
        return Err(AppError::BadRequest(
            "game slug must contain letters or numbers".to_string(),
        ));
    }

    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::NewGame;

    #[test]
    fn new_game_rejects_empty_title() {
        let result = NewGame::new(
            "game_1".to_string(),
            "   ".to_string(),
            "my-game".to_string(),
            None,
            "user_1".to_string(),
        );

        assert!(result.is_err());
    }

    #[test]
    fn new_game_normalizes_slug() {
        let game = NewGame::new(
            "game_1".to_string(),
            "My Game".to_string(),
            "  My__Game  Alpha  ".to_string(),
            Some("  Test description  ".to_string()),
            "user_1".to_string(),
        )
        .expect("new game should normalize values");

        assert_eq!(game.slug, "my-game-alpha");
        assert_eq!(game.description.as_deref(), Some("Test description"));
    }

    #[test]
    fn new_game_rejects_invalid_slug() {
        let result = NewGame::new(
            "game_1".to_string(),
            "My Game".to_string(),
            "___".to_string(),
            None,
            "user_1".to_string(),
        );

        assert!(result.is_err());
    }
}
