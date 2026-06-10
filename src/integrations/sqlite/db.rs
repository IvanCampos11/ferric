use sqlx::sqlite::SqlitePoolOptions;
use sqlx::SqlitePool;
use std::error::Error;

pub async fn init(database_url: &str) -> Result<SqlitePool, Box<dyn Error + Send + Sync>> {
	let pool = SqlitePoolOptions::new()
		.max_connections(5)
		.connect(database_url)
		.await?;

	Ok(pool)
}