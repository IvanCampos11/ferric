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
use ferric::storage::Stores;
use ferric::{auth, library};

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
    /// Back up the database to the [backup] store now. With a folder,
    /// export everything instead: database, cloud saves and artwork
    /// (safe while the server is running)
    Backup { destination: Option<PathBuf> },
    /// Print the manifest Ferric builds for a folder (as JSON), e.g. to
    /// check a desktop client's own manifest code against
    Manifest { folder: PathBuf },
    /// Restore the newest database backup into a temporary folder and check
    /// it (age, integrity, row counts, a sample of saves and game data read
    /// back from the stores). Reads the live database to find where backups
    /// go; never writes to it or to any store. Exits with 1 if something is
    /// wrong.
    RestoreDrill {
        /// Cloud saves and game blobs to read back (each)
        #[arg(long, default_value_t = 5)]
        sample: usize,
        /// Stop reading samples after this many MiB
        #[arg(long, default_value_t = 256)]
        max_mib: u64,
        /// Folder for the scratch copy (default: the system temp folder)
        #[arg(long)]
        work_dir: Option<PathBuf>,
        /// Fail if the newest backup is older than this many days
        /// [default: 3, or two backup intervals if that is longer]
        #[arg(long)]
        max_age_days: Option<u64>,
    },
    /// Check or reorganise storage (local folders and S3 buckets)
    #[command(subcommand)]
    Storage(StorageCommand),
}

#[derive(Subcommand)]
enum StorageCommand {
    /// Write, read back and delete a test object in every store
    Check,
    /// Move cloud saves and artwork into the stores the config now names
    /// (e.g. after changing [saves] storage). Safe while running.
    Migrate,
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
    if let Command::Manifest { folder } = &command {
        let layout = config.manifest_layout;
        let folder = folder.clone();
        let manifest =
            tokio::task::spawn_blocking(move || library::manifest::generate(&folder, layout))
                .await
                .map_err(|error| Error::Internal(error.to_string()))??;
        println!(
            "{}",
            serde_json::to_string_pretty(&manifest)
                .map_err(|error| Error::Internal(error.to_string()))?
        );
        return Ok(());
    }

    if let Command::RestoreDrill {
        sample,
        max_mib,
        work_dir,
        max_age_days,
    } = &command
    {
        let options = ferric::drill::Options {
            sample: *sample,
            max_mib: *max_mib,
            work_dir: work_dir.clone(),
            max_age_days: *max_age_days,
        };
        let report = ferric::drill::run(&config, &options).await?;
        println!("{}", report.render());
        if !report.passed() {
            std::process::exit(1);
        }
        return Ok(());
    }
    let pool = ferric::upgrade::open(&config).await?;
    match command {
        Command::Serve | Command::Manifest { .. } | Command::RestoreDrill { .. } => unreachable!(),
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

        Command::Backup {
            destination: Some(destination),
        } => {
            let stores = Stores::load(&pool, &config).await?;
            let report = ferric::backup::export(&pool, &config, &stores, &destination).await?;
            println!(
                "exported the database, {} cloud save(s) and {} artwork file(s) to {}",
                report.saves,
                report.artwork,
                destination.display()
            );
            if !report.problems.is_empty() {
                for problem in &report.problems {
                    eprintln!("  problem: {problem}");
                }
                return Err(Error::Internal(format!(
                    "{} file(s) could not be exported intact",
                    report.problems.len()
                )));
            }
        }
        Command::Backup { destination: None } => {
            let stores = Stores::load(&pool, &config).await?;
            let key = ferric::backup::run(&pool, &config, &stores).await?;
            println!(
                "database backed up to {key} in storage {:?} ({})",
                stores.backups().id(),
                stores.backups().describe()
            );
        }

        Command::Storage(StorageCommand::Check) => {
            let stores = Stores::load(&pool, &config).await?;
            let mut failed = 0;
            for store in stores.all() {
                match ferric::storage::check(&store).await {
                    Ok(()) => println!("ok      {:<12} {}", store.id(), store.describe()),
                    Err(error) => {
                        failed += 1;
                        println!("FAILED  {:<12} {error}", store.id());
                    }
                }
            }
            if failed > 0 {
                return Err(Error::Internal(format!(
                    "{failed} store(s) failed the check"
                )));
            }
        }
        Command::Storage(StorageCommand::Migrate) => {
            let stores = Stores::load(&pool, &config).await?;
            let saves = ferric::saves::migrate(&pool, &config, &stores).await?;
            println!(
                "cloud saves: moved {} to storage {:?}",
                saves.moved,
                stores.saves().id()
            );
            let artwork = ferric::assets::migrate(&pool, &stores).await?;
            println!(
                "artwork: moved {} to storage {:?}",
                artwork.moved,
                stores.artwork().id()
            );
            if saves.failed + artwork.failed > 0 {
                return Err(Error::Internal(format!(
                    "{} item(s) could not be moved; see the log above. Nothing was lost: \
                     they stay where they were.",
                    saves.failed + artwork.failed
                )));
            }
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
