use std::env;
use std::error::Error;
use std::fmt;

const DEFAULT_SERVER_HOST: &str = "127.0.0.1";
const DEFAULT_SERVER_PORT: u16 = 8080;
const DEFAULT_DATABASE_URL: &str = "sqlite://ferric.db";
const DEFAULT_ENVIRONMENT: &str = "development";
const DEFAULT_AUTH_ACCESS_TOKEN_TTL_SECONDS: i64 = 60 * 60 * 24;
const DEFAULT_DEVELOPMENT_AUTH_TOKEN_SECRET: &str = "ferric-development-token-secret-change-me";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppConfig {
    pub server: ServerConfig,
    pub database: DatabaseConfig,
    pub auth: AuthConfig,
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
pub struct AuthConfig {
    pub token_secret: String,
    pub access_token_ttl_seconds: i64,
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
    InvalidAccessTokenTtl(String),
    MissingAuthTokenSecret,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::InvalidPort(value) => {
                write!(f, "invalid FERRIC_SERVER_PORT value: {value}")
            }
            ConfigError::InvalidAccessTokenTtl(value) => {
                write!(
                    f,
                    "invalid FERRIC_AUTH_ACCESS_TOKEN_TTL_SECONDS value: {value}"
                )
            }
            ConfigError::MissingAuthTokenSecret => {
                write!(f, "missing FERRIC_AUTH_TOKEN_SECRET")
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
        let environment = EnvironmentMode::from_env(
            env::var("FERRIC_ENVIRONMENT").unwrap_or_else(|_| DEFAULT_ENVIRONMENT.to_string()),
        );

        let server = ServerConfig {
            host: env::var("FERRIC_SERVER_HOST")
                .unwrap_or_else(|_| DEFAULT_SERVER_HOST.to_string()),
            port: parse_port(env::var("FERRIC_SERVER_PORT").ok())?,
        };

        let database = DatabaseConfig {
            url: env::var("FERRIC_DATABASE_URL")
                .unwrap_or_else(|_| DEFAULT_DATABASE_URL.to_string()),
        };

        let auth = AuthConfig {
            token_secret: load_auth_token_secret(&environment)?,
            access_token_ttl_seconds: parse_access_token_ttl(
                env::var("FERRIC_AUTH_ACCESS_TOKEN_TTL_SECONDS").ok(),
            )?,
        };

        Ok(Self {
            server,
            database,
            auth,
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
        Some(value) => value
            .parse::<u16>()
            .map_err(|_| ConfigError::InvalidPort(value)),
        None => Ok(DEFAULT_SERVER_PORT),
    }
}

fn parse_access_token_ttl(value: Option<String>) -> Result<i64, ConfigError> {
    match value {
        Some(value) => value
            .parse::<i64>()
            .map_err(|_| ConfigError::InvalidAccessTokenTtl(value)),
        None => Ok(DEFAULT_AUTH_ACCESS_TOKEN_TTL_SECONDS),
    }
}

fn load_auth_token_secret(environment: &EnvironmentMode) -> Result<String, ConfigError> {
    match env::var("FERRIC_AUTH_TOKEN_SECRET") {
        Ok(value) => Ok(value),
        Err(_) => match environment {
            EnvironmentMode::Development | EnvironmentMode::Test => {
                Ok(DEFAULT_DEVELOPMENT_AUTH_TOKEN_SECRET.to_string())
            }
            _ => Err(ConfigError::MissingAuthTokenSecret),
        },
    }
}
