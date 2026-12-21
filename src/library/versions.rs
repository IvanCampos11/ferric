//! Versions of a game: import, edits, deletion and the current-version rule.

use super::*;

pub async fn list_versions(pool: &SqlitePool, game_id: &str) -> Result<Vec<Version>> {
    Ok(sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {VERSION_COLUMNS} FROM game_versions WHERE game_id = ?
         ORDER BY created_at DESC, name DESC"
    )))
    .bind(game_id)
    .fetch_all(pool)
    .await?)
}

pub async fn get_version(pool: &SqlitePool, id: &str) -> Result<Version> {
    sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {VERSION_COLUMNS} FROM game_versions WHERE id = ?"
    )))
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::NotFound)
}

/// Commands are run by the client relative to the install folder, so they
/// must not be absolute or climb out with `..`.
pub fn validate_command(command: &str) -> Result<String> {
    let command = command.trim();
    if command.is_empty() || command.len() > 1024 {
        return Err(Error::bad_request("commands must be 1-1024 characters"));
    }
    if command.contains(['\n', '\r', '\0']) {
        return Err(Error::bad_request("commands must be a single line"));
    }
    let program = program_path(command);
    let absolute = program.starts_with(['/', '\\']) || program.chars().nth(1) == Some(':');
    let climbs = program.split(['/', '\\']).any(|part| part == "..");
    if absolute || climbs {
        return Err(Error::bad_request(
            "the program must be a path inside the version folder",
        ));
    }
    Ok(command.to_string())
}

/// The program part of a command: the first word, or the text between
/// double quotes when it starts with one (paths with spaces).
pub fn program_path(command: &str) -> &str {
    let command = command.trim_start();
    if let Some(rest) = command.strip_prefix('"') {
        return rest.split('"').next().unwrap_or_default();
    }
    command.split_whitespace().next().unwrap_or_default()
}

fn clean_setup(setup: Option<&str>) -> Result<Option<String>> {
    setup
        .filter(|command| !command.trim().is_empty())
        .map(validate_command)
        .transpose()
}

pub struct NewVersion<'a> {
    pub name: &'a str,
    pub platform: Platform,
    pub channel: Channel,
    pub launch_command: &'a str,
    pub setup_command: Option<&'a str>,
    /// Become the current version for its platform/channel once indexed.
    pub make_current: bool,
    /// For a loose-file game: the files making up the version.
    pub source_files: Option<&'a [String]>,
}

/// Register a version folder. Its manifest is built in the background.
pub async fn import_version(
    pool: &SqlitePool,
    config: &Config,
    game: &Game,
    input: NewVersion<'_>,
) -> Result<Version> {
    if !is_safe_component(input.name)
        || !scan::is_real_dir(&version_dir(config, game, input.name)?).await
    {
        return Err(Error::bad_request("that version folder does not exist"));
    }
    insert_version(pool, game, input).await
}

/// Record a version (no folder checks: uploaded versions have no folder).
pub async fn insert_version(
    pool: &SqlitePool,
    game: &Game,
    input: NewVersion<'_>,
) -> Result<Version> {
    if !is_safe_component(input.name) {
        return Err(Error::bad_request("invalid version name"));
    }
    let launch_command = validate_command(input.launch_command)?;
    let setup_command = clean_setup(input.setup_command)?;
    let source_files = input
        .source_files
        .map(serde_json::to_string)
        .transpose()
        .map_err(|error| Error::Internal(error.to_string()))?;

    let result = sqlx::query_as::<_, Version>(AssertSqlSafe(format!(
        "INSERT INTO game_versions (id, game_id, name, platform, channel, promote_when_ready,
                                    launch_command, setup_command, created_at, source_files)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING {VERSION_COLUMNS}"
    )))
    .bind(new_id("ver"))
    .bind(&game.id)
    .bind(input.name)
    .bind(input.platform.as_str())
    .bind(input.channel.as_str())
    .bind(input.make_current)
    .bind(launch_command)
    .bind(setup_command)
    .bind(now())
    .bind(source_files)
    .fetch_one(pool)
    .await;

    match result {
        Err(error) if is_unique_violation(&error) => {
            Err(Error::Conflict("that version is already imported".into()))
        }
        Err(error) => Err(error.into()),
        Ok(version) => {
            unignore_folder(pool, &game.library_id, &game.folder, input.name).await?;
            Ok(version)
        }
    }
}

/// Edit launch/setup commands and channel. Moving a version to another
/// channel drops its "current" status there.
pub async fn update_version(
    pool: &SqlitePool,
    id: &str,
    channel: Channel,
    launch_command: &str,
    setup_command: Option<&str>,
) -> Result<()> {
    let version = get_version(pool, id).await?;
    let launch_command = validate_command(launch_command)?;
    let setup_command = clean_setup(setup_command)?;
    let channel_changed = version.channel != channel.as_str();

    let mut tx = pool.begin().await?;
    sqlx::query(
        "UPDATE game_versions SET channel = ?, launch_command = ?, setup_command = ?,
             is_current = CASE WHEN ? THEN 0 ELSE is_current END
         WHERE id = ?",
    )
    .bind(channel.as_str())
    .bind(launch_command)
    .bind(setup_command)
    .bind(channel_changed)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if channel_changed {
        ensure_current(
            &mut tx,
            &version.game_id,
            &version.platform,
            &version.channel,
        )
        .await?;
        ensure_current(
            &mut tx,
            &version.game_id,
            &version.platform,
            channel.as_str(),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Remove a version from Ferric. Its folder stays on disk and is skipped by
/// auto-import until someone imports it by hand.
pub async fn delete_version(pool: &SqlitePool, id: &str) -> Result<()> {
    let version = get_version(pool, id).await?;
    let game = get_game(pool, &version.game_id).await?;
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM game_versions WHERE id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    ignore_folder(&mut tx, &game.library_id, &game.folder, &version.name).await?;
    ensure_current(
        &mut tx,
        &version.game_id,
        &version.platform,
        &version.channel,
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Make a ready version the one clients install/update to for its
/// platform and channel.
pub async fn set_current_version(pool: &SqlitePool, id: &str) -> Result<()> {
    let version = get_version(pool, id).await?;
    if !version.is_ready() {
        return Err(Error::bad_request(
            "only indexed (ready) versions can be made current",
        ));
    }
    let mut tx = pool.begin().await?;
    make_current(&mut tx, &version).await?;
    tx.commit().await?;
    Ok(())
}

pub(super) async fn make_current(conn: &mut SqliteConnection, version: &Version) -> Result<()> {
    sqlx::query(
        "UPDATE game_versions SET is_current = 0
         WHERE game_id = ? AND platform = ? AND channel = ? AND is_current = 1",
    )
    .bind(&version.game_id)
    .bind(&version.platform)
    .bind(&version.channel)
    .execute(&mut *conn)
    .await?;
    sqlx::query("UPDATE game_versions SET is_current = 1, promote_when_ready = 0 WHERE id = ?")
        .bind(&version.id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// If no version is current for this game/platform/channel, promote the
/// newest ready one (if any).
pub(super) async fn ensure_current(
    conn: &mut SqliteConnection,
    game_id: &str,
    platform: &str,
    channel: &str,
) -> Result<()> {
    sqlx::query(
        "UPDATE game_versions SET is_current = 1 WHERE id = (
             SELECT id FROM game_versions
             WHERE game_id = ?1 AND platform = ?2 AND channel = ?3 AND manifest_status = 'ready'
             ORDER BY created_at DESC, name DESC LIMIT 1)
         AND NOT EXISTS (
             SELECT 1 FROM game_versions
             WHERE game_id = ?1 AND platform = ?2 AND channel = ?3 AND is_current = 1)",
    )
    .bind(game_id)
    .bind(platform)
    .bind(channel)
    .execute(&mut *conn)
    .await?;
    Ok(())
}
