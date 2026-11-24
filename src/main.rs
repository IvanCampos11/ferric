use std::io::BufRead;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use std::io::IsTerminal;

use tracing::Level;
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::prelude::*;
use tracing_subscriber::{fmt, EnvFilter};

use ferric::config::Config;
use ferric::error::{Error, Result};
use ferric::{auth, db, library};

#[derive(Parser)]
#[command(version, about = "Self-hosted game distribution server")]
struct Cli {
    /// Path to ferric.toml (default: $FERRIC_CONFIG, then ./ferric.toml)
    #[arg(short, long, global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the web server (default)
    Serve,
    /// Apply database migrations and exit
    Migrate,
    /// Manage user accounts
    #[command(subcommand)]
    User(UserCommand),
    /// Create an invite link
    Invite {
        /// The invited account will be an admin
        #[arg(long)]
        admin: bool,
        /// Days until the link expires (default: auth.invite_ttl_days)
        #[arg(long)]
        days: Option<i64>,
    },
    /// List library folders that haven't been imported
    Scan,
    /// Write a consistent copy of the database (safe while running)
    Backup { destination: PathBuf },
}

#[derive(Subcommand)]
enum UserCommand {
    /// Create a user (prompts for the password)
    Create {
        username: String,
        #[arg(long)]
        admin: bool,
        #[arg(long)]
        display_name: Option<String>,
        /// Read the password from the first line of stdin
        #[arg(long)]
        password_stdin: bool,
    },
    /// Reset a user's password (signs out their browser sessions)
    SetPassword {
        username: String,
        #[arg(long)]
        password_stdin: bool,
    },
    Disable {
        username: String,
    },
    Enable {
        username: String,
    },
    List,
}

#[rocket::main]
async fn main() -> ExitCode {
    init_logging();
    let cli = Cli::parse();
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Logs go through `tracing`; Rocket's own `log` output is bridged in.
/// `RUST_LOG` overrides the defaults (and then nothing is hidden).
fn init_logging() {
    let custom = std::env::var_os("RUST_LOG").is_some();
    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,rocket=warn,sqlx=warn"));
    // By default hide Rocket's per-request chatter (targets ending in "::_",
    // e.g. "guard failed" on every 401) unless it's an error.
    let quiet = (!custom).then(|| {
        filter_fn(|meta| !meta.target().ends_with("::_") || *meta.level() <= Level::ERROR)
    });
    tracing_subscriber::registry()
        .with(env_filter)
        .with(quiet)
        .with(fmt::layer().with_ansi(std::io::stdout().is_terminal()))
        .init();
}

async fn run(cli: Cli) -> Result<()> {
    let config =
        Config::load(cli.config.as_deref()).map_err(|error| Error::Internal(error.to_string()))?;

    let command = cli.command.unwrap_or(Command::Serve);
    if let Command::Serve = command {
        return ferric::serve(config).await;
    }

    let pool = db::connect(&config.database_path()).await?;
    match command {
        Command::Serve => unreachable!(),
        Command::Migrate => println!("database is up to date"),

        Command::User(UserCommand::Create {
            username,
            admin,
            display_name,
            password_stdin,
        }) => {
            let password = read_password(password_stdin, true)?;
            let user = auth::create_user(
                &pool,
                auth::NewUser {
                    username,
                    display_name,
                    password,
                    is_admin: admin,
                },
            )
            .await?;
            println!(
                "created {}user {}",
                if user.is_admin { "admin " } else { "" },
                user.username
            );
        }
        Command::User(UserCommand::SetPassword {
            username,
            password_stdin,
        }) => {
            let user = find_user(&pool, &username).await?;
            let password = read_password(password_stdin, true)?;
            auth::set_password(&pool, &user.id, &password).await?;
            println!("password updated for {}", user.username);
        }
        Command::User(UserCommand::Disable { username }) => {
            let user = find_user(&pool, &username).await?;
            auth::set_disabled(&pool, &user.id, true).await?;
            println!("disabled {}", user.username);
        }
        Command::User(UserCommand::Enable { username }) => {
            let user = find_user(&pool, &username).await?;
            auth::set_disabled(&pool, &user.id, false).await?;
            println!("enabled {}", user.username);
        }
        Command::User(UserCommand::List) => {
            for user in auth::list_users(&pool).await? {
                println!(
                    "{:<24} {:<6} {}",
                    user.username,
                    if user.is_admin { "admin" } else { "" },
                    if user.is_disabled() { "disabled" } else { "" }
                );
            }
        }

        Command::Invite { admin, days } => {
            let days = days.unwrap_or(config.auth.invite_ttl_days).max(1);
            let token = auth::create_invite(&pool, None, admin, days).await?;
            println!("{}", auth::invite_url(&config.server.public_url, &token));
        }

        Command::Scan => {
            for library in library::scan::scan_libraries(&pool, &config).await? {
                println!("[{}] {}", library.id, library.path);
                if let Some(error) = library.error {
                    println!("  error: {error}");
                }
                for folder in library.unimported {
                    println!("  + {folder}");
                }
            }
        }

        Command::Backup { destination } => {
            db::backup(&pool, &destination).await?;
            println!("database written to {}", destination.display());
        }
    }
    Ok(())
}

async fn find_user(pool: &sqlx::SqlitePool, username: &str) -> Result<auth::User> {
    auth::find_user_by_username(pool, username)
        .await?
        .ok_or_else(|| Error::bad_request(format!("no user named {username:?}")))
}

fn read_password(from_stdin: bool, confirm: bool) -> Result<String> {
    if from_stdin {
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        return Ok(line.trim_end_matches(['\r', '\n']).to_string());
    }
    let password = rpassword::prompt_password("Password: ")?;
    if confirm && rpassword::prompt_password("Confirm password: ")? != password {
        return Err(Error::bad_request("passwords do not match"));
    }
    Ok(password)
}
