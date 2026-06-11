use crate::config::AppConfig;
use crate::integrations::sqlite::db;
use crate::integrations::sqlite::migrations as sqlite_migrations;
use std::error::Error;

pub mod config;
pub mod core;
pub mod integrations;
pub mod web;

pub async fn run() -> Result<(), Box<dyn Error + Send + Sync>> {
    let config = config::load()?;

    let database = init_db(&config).await?;
    run_migrations(&database).await?;

    let app = web::build_app(&config, database);
    web::launch(app).await?;

    Ok(())
}

async fn init_db(config: &AppConfig) -> Result<sqlx::SqlitePool, Box<dyn Error + Send + Sync>> {
    db::init(&config.database.url).await
}

async fn run_migrations(database: &sqlx::SqlitePool) -> Result<(), Box<dyn Error + Send + Sync>> {
    sqlite_migrations::run(database)
        .await
        .map_err(|error| std::io::Error::other(format!("database migrations failed: {error}")))?;
    Ok(())
}
