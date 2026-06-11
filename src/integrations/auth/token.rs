use jsonwebtoken::errors::ErrorKind;
use jsonwebtoken::{decode, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::core::error::AppError;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthTokenClaims {
    pub sub: String,
    pub jti: String,
    pub exp: i64,
}

#[derive(Clone)]
pub struct AuthTokenManager {
    encoding_key: EncodingKey,
    decoding_key: DecodingKey,
    token_ttl_seconds: i64,
}

impl AuthTokenManager {
    pub fn new(secret: &str, token_ttl_seconds: i64) -> Self {
        Self {
            encoding_key: EncodingKey::from_secret(secret.as_bytes()),
            decoding_key: DecodingKey::from_secret(secret.as_bytes()),
            token_ttl_seconds,
        }
    }

    pub fn issue_for_user(&self, user_id: &str) -> Result<String, AppError> {
        let expires_at = OffsetDateTime::now_utc()
            .unix_timestamp()
            .saturating_add(self.token_ttl_seconds);
        let claims = AuthTokenClaims {
            sub: user_id.to_string(),
            jti: Uuid::new_v4().to_string(),
            exp: expires_at,
        };

        encode(&Header::new(Algorithm::HS256), &claims, &self.encoding_key)
            .map_err(|error| AppError::Internal(format!("token issuance failed: {error}")))
    }

    pub fn validate(&self, token: &str) -> Result<AuthTokenClaims, AppError> {
        let mut validation = Validation::new(Algorithm::HS256);
        validation.validate_exp = true;
        validation.leeway = 0;

        decode::<AuthTokenClaims>(token, &self.decoding_key, &validation)
            .map(|data| data.claims)
            .map_err(|error| match error.kind() {
                ErrorKind::ExpiredSignature
                | ErrorKind::InvalidToken
                | ErrorKind::InvalidSignature
                | ErrorKind::InvalidAlgorithm
                | ErrorKind::Base64(_)
                | ErrorKind::Json(_) => AppError::Unauthorized,
                _ => AppError::Internal(format!("token validation failed: {error}")),
            })
    }

    pub fn token_ttl_seconds(&self) -> i64 {
        self.token_ttl_seconds
    }
}

#[cfg(test)]
mod tests {
    use super::AuthTokenManager;

    #[test]
    fn issues_and_validates_token() {
        let manager = AuthTokenManager::new("test-secret", 3600);
        let token = manager
            .issue_for_user("user_1")
            .expect("token should be issued");

        let claims = manager.validate(&token).expect("token should validate");
        assert_eq!(claims.sub, "user_1");
        assert_eq!(claims.jti.len(), 36, "jti should be a UUID");
    }

    #[test]
    fn rejects_invalid_token() {
        let manager = AuthTokenManager::new("test-secret", 3600);
        let result = manager.validate("not-a-valid-token");

        assert!(matches!(
            result,
            Err(crate::core::error::AppError::Unauthorized)
        ));
    }
}
