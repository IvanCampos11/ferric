use sqlx::sqlite::SqliteConnectOptions;
use sqlx::sqlite::SqlitePoolOptions;
use sqlx::SqlitePool;
use std::error::Error;
use std::str::FromStr;

pub async fn init(database_url: &str) -> Result<SqlitePool, Box<dyn Error + Send + Sync>> {
	let options = SqliteConnectOptions::from_str(database_url)?.create_if_missing(true);

	let pool = SqlitePoolOptions::new()
		.max_connections(5)
		.connect_with(options)
		.await?;

	Ok(pool)
}