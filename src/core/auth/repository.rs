use async_trait::async_trait;
use time::OffsetDateTime;

use crate::core::error::AppError;

use super::model::{InviteToken, NewInviteToken};

#[async_trait]
pub trait InviteTokenRepository: Send + Sync {
    async fn create(&self, new_invite_token: NewInviteToken) -> Result<InviteToken, AppError>;

    async fn find_valid_by_token_hash(
        &self,
        token_hash: &str,
        as_of: OffsetDateTime,
    ) -> Result<Option<InviteToken>, AppError>;

    async fn mark_used(
        &self,
        invite_token_id: &str,
        used_by_user_id: &str,
        used_at: OffsetDateTime,
    ) -> Result<bool, AppError>;
}
