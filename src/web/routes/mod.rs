use rocket::{routes, Route};

pub mod auth;
pub mod health;

pub fn routes() -> Vec<Route> {
    routes![
        health::get_health,
        auth::post_login,
        auth::post_logout,
        auth::get_me
    ]
}
