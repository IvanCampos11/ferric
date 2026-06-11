use time::OffsetDateTime;

use crate::core::users::UserId;

pub type InviteTokenId = String;
pub type InviteTokenHash = String;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InviteToken {
    pub id: InviteTokenId,
    pub token_hash: InviteTokenHash,
    pub created_by_user_id: Option<UserId>,
    pub created_at: OffsetDateTime,
    pub expires_at: Option<OffsetDateTime>,
    pub used_at: Option<OffsetDateTime>,
    pub used_by_user_id: Option<UserId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewInviteToken {
    pub id: InviteTokenId,
    pub token_hash: InviteTokenHash,
    pub created_by_user_id: Option<UserId>,
    pub expires_at: Option<OffsetDateTime>,
}

impl InviteToken {
    pub fn is_used(&self) -> bool {
        self.used_at.is_some()
    }
}
