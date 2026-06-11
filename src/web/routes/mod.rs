use rocket::{routes, Route};

pub mod auth;
pub mod health;
pub mod games;

pub fn routes() -> Vec<Route> {
    routes![
        health::get_health,
        auth::post_login,
        auth::post_logout,
        auth::get_me,
        games::get_games,
        games::get_game_by_id
    ]
}
