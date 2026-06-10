pub mod config;
pub mod core;
pub mod integrations;
pub mod web;

pub fn run() -> Result<config::AppConfig, config::ConfigError> {
    config::load()
}
