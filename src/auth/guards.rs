//! Request guards: `CurrentUser` (browser session cookie) and `AdminUser`.
//!
//! A failing guard yields 401/403; the catchers in `web.rs` turn a 401 on an
//! HTML page into a redirect to `/login`.

use std::ops::Deref;

use rocket::http::Status;
use rocket::outcome::try_outcome;
use rocket::request::{FromRequest, Outcome, Request};

use super::User;
use crate::state::AppState;

pub const SESSION_COOKIE: &str = "ferric_session";

#[derive(Debug, Clone)]
pub struct CurrentUser(pub User);

impl Deref for CurrentUser {
    type Target = User;
    fn deref(&self) -> &User {
        &self.0
    }
}

#[rocket::async_trait]
impl<'r> FromRequest<'r> for CurrentUser {
    type Error = ();

    async fn from_request(request: &'r Request<'_>) -> Outcome<Self, ()> {
        // Cache per request so stacking guards doesn't repeat the DB lookup.
        let cached = request
            .local_cache_async(async {
                let state = request.rocket().state::<AppState>()?;
                let token = request.cookies().get(SESSION_COOKIE)?.value().to_string();
                match super::user_for_session(&state.pool, &token).await {
                    Ok(user) => user,
                    Err(error) => {
                        tracing::error!(%error, "session lookup failed");
                        None
                    }
                }
            })
            .await;

        match cached {
            Some(user) => Outcome::Success(CurrentUser(user.clone())),
            None => Outcome::Error((Status::Unauthorized, ())),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AdminUser(pub User);

impl Deref for AdminUser {
    type Target = User;
    fn deref(&self) -> &User {
        &self.0
    }
}

#[rocket::async_trait]
impl<'r> FromRequest<'r> for AdminUser {
    type Error = ();

    async fn from_request(request: &'r Request<'_>) -> Outcome<Self, ()> {
        let CurrentUser(user) = try_outcome!(request.guard::<CurrentUser>().await);
        if user.is_admin {
            Outcome::Success(AdminUser(user))
        } else {
            Outcome::Error((Status::Forbidden, ()))
        }
    }
}
