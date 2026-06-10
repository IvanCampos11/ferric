use std::env;
use std::error::Error;
use std::fmt;

const DEFAULT_SERVER_HOST: &str = "127.0.0.1";
const DEFAULT_SERVER_PORT: u16 = 8080;
const DEFAULT_DATABASE_URL: &str = "sqlite://ferric.db";
const DEFAULT_ENVIRONMENT: &str = "development";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppConfig {
	pub server: ServerConfig,
	pub database: DatabaseConfig,
	pub environment: EnvironmentMode,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerConfig {
	pub host: String,
	pub port: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatabaseConfig {
	pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnvironmentMode {
	Development,
	Staging,
	Production,
	Test,
	Custom(String),
}

#[derive(Debug)]
pub enum ConfigError {
	InvalidPort(String),
}

impl fmt::Display for ConfigError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			ConfigError::InvalidPort(value) => {
				write!(f, "invalid FERRIC_SERVER_PORT value: {value}")
			}
		}
	}
}

impl Error for ConfigError {}

impl AppConfig {
	pub fn load() -> Result<Self, ConfigError> {
		dotenvy::dotenv().ok();
		Self::from_env()
	}

	fn from_env() -> Result<Self, ConfigError> {
		let server = ServerConfig {
			host: env::var("FERRIC_SERVER_HOST")
				.unwrap_or_else(|_| DEFAULT_SERVER_HOST.to_string()),
			port: parse_port(env::var("FERRIC_SERVER_PORT").ok())?,
		};

		let database = DatabaseConfig {
			url: env::var("FERRIC_DATABASE_URL")
				.unwrap_or_else(|_| DEFAULT_DATABASE_URL.to_string()),
		};

		let environment = EnvironmentMode::from_env(
			env::var("FERRIC_ENVIRONMENT").unwrap_or_else(|_| DEFAULT_ENVIRONMENT.to_string()),
		);

		Ok(Self {
			server,
			database,
			environment,
		})
	}
}

pub fn load() -> Result<AppConfig, ConfigError> {
	AppConfig::load()
}

impl EnvironmentMode {
	fn from_env(value: String) -> Self {
		let normalized = value.to_lowercase();

		match normalized.as_str() {
			"development" | "dev" => EnvironmentMode::Development,
			"staging" => EnvironmentMode::Staging,
			"production" | "prod" => EnvironmentMode::Production,
			"test" => EnvironmentMode::Test,
			_ => EnvironmentMode::Custom(value),
		}
	}

	pub fn as_str(&self) -> &str {
		match self {
			EnvironmentMode::Development => "development",
			EnvironmentMode::Staging => "staging",
			EnvironmentMode::Production => "production",
			EnvironmentMode::Test => "test",
			EnvironmentMode::Custom(value) => value.as_str(),
		}
	}
}

fn parse_port(value: Option<String>) -> Result<u16, ConfigError> {
	match value {
		Some(value) => value.parse::<u16>().map_err(|_| ConfigError::InvalidPort(value)),
		None => Ok(DEFAULT_SERVER_PORT),
	}
}
