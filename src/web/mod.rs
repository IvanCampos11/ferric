use crate::config::AppConfig;
use rocket::figment::Figment;
use rocket::Build;
use rocket::Rocket;
use sqlx::SqlitePool;

pub mod errors;
pub mod routes;

pub fn build_app(config: &AppConfig, database: SqlitePool) -> Rocket<Build> {
	let figment: Figment = rocket::Config::figment()
		.merge(("address", config.server.host.clone()))
		.merge(("port", config.server.port))
		.merge(("cli_colors", false));

	rocket::custom(figment)
		.manage(database)
		.mount("/", routes::routes())
}

pub async fn launch(app: Rocket<Build>) -> Result<(), rocket::Error> {
	app.launch().await?;
	Ok(())
}
