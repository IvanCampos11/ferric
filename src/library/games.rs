//! Games: listing, import, edits, deletion.

use super::*;

pub async fn list_games(pool: &SqlitePool, include_archived: bool) -> Result<Vec<GameListItem>> {
    Ok(sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {},
            (SELECT GROUP_CONCAT(DISTINCT v.platform) FROM game_versions v
             WHERE v.game_id = g.id AND v.manifest_status = 'ready' AND v.damaged = 0) AS platforms
         FROM games g
         WHERE g.deleted_at IS NULL AND (? OR g.archived_at IS NULL)
         ORDER BY g.title COLLATE NOCASE",
        prefixed(GAME_COLUMNS, "g")
    )))
    .bind(include_archived)
    .fetch_all(pool)
    .await?)
}

pub async fn get_game(pool: &SqlitePool, id: &str) -> Result<Game> {
    sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {GAME_COLUMNS} FROM games WHERE id = ?"
    )))
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::NotFound)
}

pub async fn get_game_by_slug(pool: &SqlitePool, slug: &str) -> Result<Game> {
    sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {GAME_COLUMNS} FROM games WHERE slug = ?"
    )))
    .bind(slug)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::NotFound)
}

fn clean_title(title: &str) -> Result<String> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > 200 {
        return Err(Error::bad_request("title must be 1-200 characters"));
    }
    Ok(title.to_string())
}

/// Trim, drop if empty, enforce a length limit.
fn clean_text(value: Option<&str>, max_chars: usize, what: &str) -> Result<Option<String>> {
    let value = value.map(str::trim).filter(|text| !text.is_empty());
    if value.is_some_and(|text| text.chars().count() > max_chars) {
        return Err(Error::bad_request(format!("{what} is too long")));
    }
    Ok(value.map(str::to_string))
}

/// Import a game folder from a library. `title` falls back to the folder's
/// `ferric.game.toml`, then to the folder name. Hints from that file
/// (PCGamingWiki page, Steam app id) are stored for metadata lookups.
pub async fn import_game(
    pool: &SqlitePool,
    config: &Config,
    library_id: &str,
    folder: &str,
    title: Option<&str>,
) -> Result<Game> {
    let library = config
        .library(library_id)
        .ok_or_else(|| Error::bad_request("unknown library"))?;
    let dir = library.path.join(folder);
    if !is_safe_component(folder) || !scan::is_real_dir(&dir).await {
        return Err(Error::bad_request(
            "that folder does not exist in the library",
        ));
    }
    let game_spec = spec::read_game_spec(&dir)
        .await
        .map_err(Error::BadRequest)?
        .unwrap_or_default();

    let title = clean_title(
        title
            .filter(|title| !title.trim().is_empty())
            .or(game_spec.title.as_deref())
            .unwrap_or(folder),
    )?;
    let title_is_custom = game_spec.title.is_some() || title != folder;
    let pcgamingwiki_page = clean_text(game_spec.pcgamingwiki.as_deref(), 200, "pcgamingwiki")?;
    let title_id = clean_title_id(game_spec.title_id.as_deref())?;
    let game = insert_game(
        pool,
        library_id,
        folder,
        &title,
        title_is_custom,
        pcgamingwiki_page,
        game_spec.steam_app_id.map(i64::from),
    )
    .await?;
    if title_id.is_none() {
        return Ok(game);
    }
    set_title_id(pool, &game.id, title_id.as_deref()).await?;
    get_game(pool, &game.id).await
}

/// Record a game (no folder checks: uploaded games have no folder).
pub async fn insert_game(
    pool: &SqlitePool,
    library_id: &str,
    folder: &str,
    title: &str,
    title_is_custom: bool,
    pcgamingwiki_page: Option<String>,
    steam_app_id: Option<i64>,
) -> Result<Game> {
    let title = clean_title(title)?;
    let base_slug = slugify(&title)
        .or_else(|| slugify(folder))
        .unwrap_or_else(|| "game".into());

    // Try the clean slug first, then one with a random suffix.
    for slug in [base_slug.clone(), format!("{base_slug}-{}", short_suffix())] {
        let timestamp = now();
        let result = sqlx::query_as::<_, Game>(AssertSqlSafe(format!(
            "INSERT INTO games (id, slug, title, title_is_custom, library_id, folder,
                                pcgamingwiki_page, steam_app_id, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING {GAME_COLUMNS}"
        )))
        .bind(new_id("game"))
        .bind(&slug)
        .bind(&title)
        .bind(title_is_custom)
        .bind(library_id)
        .bind(folder)
        .bind(&pcgamingwiki_page)
        .bind(steam_app_id)
        .bind(timestamp)
        .bind(timestamp)
        .fetch_one(pool)
        .await;

        match result {
            Ok(game) => {
                unignore_folder(pool, library_id, folder, "").await?;
                return Ok(game);
            }
            Err(error) if is_unique_violation(&error) => {
                if error.to_string().contains("games.folder") {
                    return Err(Error::Conflict("that folder is already imported".into()));
                }
                continue; // slug taken
            }
            Err(error) => return Err(error.into()),
        }
    }
    Err(Error::Conflict(
        "could not find a free slug for this game".into(),
    ))
}

/// Editable game details (admin form).
#[derive(Debug, Default)]
pub struct GameDetails<'a> {
    pub title: &'a str,
    pub slug: &'a str,
    pub description: Option<&'a str>,
    pub developers: Option<&'a str>,
    pub publishers: Option<&'a str>,
    pub genres: Option<&'a str>,
    pub release_date: Option<&'a str>,
}

pub async fn update_game(pool: &SqlitePool, id: &str, details: &GameDetails<'_>) -> Result<()> {
    let title = clean_title(details.title)?;
    let slug = slugify(details.slug)
        .ok_or_else(|| Error::bad_request("slug must contain letters or digits"))?;

    let result = sqlx::query(
        "UPDATE games SET title_is_custom = (title_is_custom OR title <> ?), title = ?,
             slug = ?, description = ?, developers = ?, publishers = ?, genres = ?,
             release_date = ?, updated_at = ?
         WHERE id = ?",
    )
    .bind(&title)
    .bind(&title)
    .bind(slug)
    .bind(clean_text(details.description, 20_000, "description")?)
    .bind(clean_text(details.developers, 500, "developers")?)
    .bind(clean_text(details.publishers, 500, "publishers")?)
    .bind(clean_text(details.genres, 500, "genres")?)
    .bind(clean_text(details.release_date, 100, "release date")?)
    .bind(now())
    .bind(id)
    .execute(pool)
    .await;

    match result {
        Ok(done) if done.rows_affected() == 0 => Err(Error::NotFound),
        Ok(_) => Ok(()),
        Err(error) if is_unique_violation(&error) => Err(Error::Conflict(
            "another game already uses that slug".into(),
        )),
        Err(error) => Err(error.into()),
    }
}

/// Store the hints used to look a game up on PCGamingWiki / Steam.
pub async fn set_metadata_hints(
    pool: &SqlitePool,
    id: &str,
    pcgamingwiki_page: Option<&str>,
    wikipedia_page: Option<&str>,
    steam_app_id: Option<i64>,
) -> Result<()> {
    if steam_app_id.is_some_and(|app_id| app_id <= 0) {
        return Err(Error::bad_request("Steam app ID must be a positive number"));
    }
    sqlx::query(
        "UPDATE games SET pcgamingwiki_page = ?, wikipedia_page = ?, steam_app_id = ? WHERE id = ?",
    )
    .bind(clean_text(pcgamingwiki_page, 200, "PCGamingWiki page")?)
    .bind(clean_text(wikipedia_page, 200, "Wikipedia page")?)
    .bind(steam_app_id)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Set (or clear, with `None` / blank) a game's console ID.
pub async fn set_title_id(pool: &SqlitePool, id: &str, title_id: Option<&str>) -> Result<()> {
    let title_id = clean_title_id(title_id)?;
    sqlx::query("UPDATE games SET title_id = ? WHERE id = ?")
        .bind(title_id)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Console IDs are short codes: letters, digits and dashes (`0100F2C0115B6000`,
/// `GALE01`, `ULUS-10041`). Stored upper-case.
pub fn clean_title_id(value: Option<&str>) -> Result<Option<String>> {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    if value.len() > 32 || !value.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(Error::bad_request(
            "Title ID may only contain letters, digits and dashes (at most 32)",
        ));
    }
    Ok(Some(value.to_ascii_uppercase()))
}

pub async fn set_metadata_status(
    pool: &SqlitePool,
    id: &str,
    status: &str,
    error: Option<&str>,
) -> Result<()> {
    let fetched_at = matches!(status, "done" | "not_found").then(now);
    sqlx::query(
        "UPDATE games SET metadata_status = ?, metadata_error = ?,
             metadata_fetched_at = COALESCE(?, metadata_fetched_at)
         WHERE id = ?",
    )
    .bind(status)
    .bind(error)
    .bind(fetched_at)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Point a game's cover/banner at an asset (or clear it), deleting the old
/// file if nothing else uses it.
pub async fn set_game_image(
    pool: &SqlitePool,
    stores: &crate::storage::Stores,
    id: &str,
    kind: ImageKind,
    asset: Option<&str>,
) -> Result<()> {
    let column = kind.column();
    let previous: Option<Option<String>> = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT {column} FROM games WHERE id = ?"
    )))
    .bind(id)
    .fetch_optional(pool)
    .await?;
    let Some(previous) = previous else {
        return Err(Error::NotFound);
    };
    sqlx::query(AssertSqlSafe(format!(
        "UPDATE games SET {column} = ?, updated_at = ? WHERE id = ?"
    )))
    .bind(asset)
    .bind(now())
    .bind(id)
    .execute(pool)
    .await?;
    if let Some(previous) = previous.filter(|name| Some(name.as_str()) != asset) {
        crate::assets::remove_if_unused(pool, stores, &previous).await?;
    }
    Ok(())
}

pub async fn set_game_archived(pool: &SqlitePool, id: &str, archived: bool) -> Result<()> {
    let done = sqlx::query("UPDATE games SET archived_at = ?, updated_at = ? WHERE id = ?")
        .bind(archived.then(now))
        .bind(now())
        .bind(id)
        .execute(pool)
        .await?;
    if done.rows_affected() == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// Remove a game, its versions and its play history from Ferric for good
/// (games in the trash are removed by the cleanup, see `trash`). With
/// `delete_files`, its folder is deleted from the library too; otherwise the
/// folder stays and auto-import skips it until someone imports it by hand.
pub async fn delete_game(
    pool: &SqlitePool,
    config: &Config,
    stores: &crate::storage::Stores,
    id: &str,
    delete_files: bool,
) -> Result<()> {
    let game = get_game(pool, id).await?;
    // A game in the trash may have had its folder moved aside.
    let dir = match &game.trash_dir {
        Some(name) => trash::trashed_path(config, &game.library_id, name),
        None => game_dir(config, &game),
    };
    let loose_files = match game.loose_dir {
        Some(_) => Some(loose::game_files(pool, &game.id).await?),
        None => None,
    };

    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM games WHERE id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    // Version-level entries are moot once the whole folder is ignored.
    sqlx::query("DELETE FROM ignored_folders WHERE library_id = ? AND folder = ?")
        .bind(&game.library_id)
        .bind(&game.folder)
        .execute(&mut *tx)
        .await?;
    // Ignored even when deleting files, until that has fully succeeded.
    ignore_folder(&mut tx, &game.library_id, &game.folder, "").await?;
    tx.commit().await?;

    for image in [&game.cover_image, &game.banner_image]
        .into_iter()
        .flatten()
    {
        crate::assets::remove_if_unused(pool, stores, image).await?;
    }

    if delete_files {
        let dir = dir?;
        if let Some(files) = loose_files {
            // Only the game's own files: the folder holds other games too.
            loose::remove_files(&dir, &files).await.map_err(|error| {
                Error::Conflict(format!(
                    "the game was removed from Ferric, but its files could not be \
                     deleted ({error}). It won't be re-imported automatically."
                ))
            })?;
        } else if scan::is_real_dir(&dir).await {
            tokio::fs::remove_dir_all(&dir).await.map_err(|error| {
                Error::Conflict(format!(
                    "the game was removed from Ferric, but its folder could not be \
                     deleted ({error}). It won't be re-imported automatically."
                ))
            })?;
        }
        unignore_folder(pool, &game.library_id, &game.folder, "").await?;
    }
    Ok(())
}
