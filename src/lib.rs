use crate::config::{AppConfig, EnvironmentMode};
use crate::integrations::sqlite::db;
use crate::integrations::sqlite::migrations as sqlite_migrations;
use rocket::figment::Figment;
use rocket::Build;
use rocket::Rocket;
use std::error::Error;
use tracing::info;
use tracing_subscriber::EnvFilter;

pub mod config;
pub mod core;
pub mod integrations;
pub mod web;

pub async fn run() -> Result<(), Box<dyn Error + Send + Sync>> {
	let config = config::load()?;

	init_logging(&config)?;
	let database = init_db(&config).await?;
	run_migrations(&database).await?;

	let app = build_web_app(&config, database);
	launch_server(app).await?;

	Ok(())
}

fn init_logging(config: &AppConfig) -> Result<(), Box<dyn Error + Send + Sync>> {
	let default_level = match config.environment {
		EnvironmentMode::Development | EnvironmentMode::Test => "debug",
		EnvironmentMode::Staging | EnvironmentMode::Production | EnvironmentMode::Custom(_) => {
			"info"
		}
	};

	let filter = match std::env::var("RUST_LOG") {
		Ok(value) => EnvFilter::new(value),
		Err(_) => EnvFilter::new(format!("ferric={default_level},rocket={default_level}")),
	};

	tracing_subscriber::fmt()
		.with_env_filter(filter)
		.with_target(false)
		.compact()
		.try_init()?;

	info!(environment = config.environment.as_str(), "logging initialized");
	Ok(())
}

async fn init_db(config: &AppConfig) -> Result<sqlx::SqlitePool, Box<dyn Error + Send + Sync>> {
	info!(database_url = %config.database.url, "initializing database");
	db::init(&config.database.url).await
}

async fn run_migrations(database: &sqlx::SqlitePool) -> Result<(), Box<dyn Error + Send + Sync>> {
	info!("running migrations");

	sqlite_migrations::run(database).await.map_err(|error| {
		std::io::Error::other(format!("database migrations failed: {error}"))
	})?;

	info!("migrations complete");
	Ok(())
}

fn build_web_app(config: &AppConfig, database: sqlx::SqlitePool) -> Rocket<Build> {
	info!(host = %config.server.host, port = config.server.port, "building web app");

	let figment: Figment = rocket::Config::figment()
		.merge(("address", config.server.host.clone()))
		.merge(("port", config.server.port));

	rocket::custom(figment).manage(database)
}

async fn launch_server(app: Rocket<Build>) -> Result<(), rocket::Error> {
	info!("launching server");
	app.launch().await?;
	Ok(())
}
