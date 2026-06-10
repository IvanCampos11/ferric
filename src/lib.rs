pub mod config;
pub mod core;
pub mod integrations;
pub mod web;

pub async fn run() -> Result<(), rocket::Error> {
    Ok(())
}
