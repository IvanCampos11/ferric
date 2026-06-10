use rocket::{routes, Route};

pub mod health;

pub fn routes() -> Vec<Route> {
	routes![health::get_health]
}