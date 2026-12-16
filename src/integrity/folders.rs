//! Game versions served from folders, re-hashed against their index.

use tokio::io::AsyncReadExt;

use super::throttle::hash_reader;
use super::Run;
use crate::error::Result;
use crate::library::manifest::{self, ManifestFile};
use crate::storage::SizedReader;

pub(super) async fn check_folder_versions(run: &mut Run<'_>) -> Result<()> {
    let versions: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT v.id, v.name, g.id, g.title FROM game_versions v JOIN games g ON g.id = v.game_id
         WHERE v.manifest_status = 'ready' AND v.reindexing = 0 AND v.content_store IS NULL",
    )
    .fetch_all(&run.state.pool)
    .await?;
    for (version_id, name, game_id, title) in versions {
        let Ok((_, manifest)) =
            crate::library::load_manifest_with_build(&run.state.pool, &version_id).await
        else {
            continue; // deleted or re-indexed meanwhile
        };
        let game = crate::library::get_game(&run.state.pool, &game_id).await?;
        let version = crate::library::get_version(&run.state.pool, &version_id).await?;
        let root = crate::library::version_root(&run.state.config, &game, &version)?;
        run.checked_versions.insert(version_id.clone());
        run.report.versions += 1;
        for file in &manifest.files {
            if let Some(problem) = check_file(run, &root, file, manifest.chunk_size).await {
                run.damaged_versions.insert(version_id.clone());
                run.issue(
                    "version",
                    &version_id,
                    format!("{title} {name}"),
                    format!(
                        "{}: {problem}. Hidden from players until it's re-indexed (if the files \
                         were changed on purpose) or the files are restored.",
                        file.path
                    ),
                );
                break;
            }
        }
    }
    Ok(())
}

/// What's wrong with one file of a folder version, if anything.
async fn check_file(
    run: &mut Run<'_>,
    root: &std::path::Path,
    file: &ManifestFile,
    chunk_size: u64,
) -> Option<String> {
    let path = manifest::resolve(root, &file.path)?;
    let metadata = match tokio::fs::symlink_metadata(&path).await {
        Ok(metadata) if metadata.is_file() => metadata,
        _ => return Some("missing".into()),
    };
    if metadata.len() != file.size {
        return Some(format!(
            "size changed ({} bytes, indexed as {})",
            metadata.len(),
            file.size
        ));
    }
    if let Some(packed) = &file.pack {
        let reader = tokio::fs::File::open(&path).await.ok()?;
        let mut reader = SizedReader::new(reader, file.size);
        let hash = hash_reader(&mut reader, &mut run.throttle).await.ok()?;
        return (hash != packed.sha256).then(|| "contents changed or damaged".into());
    }
    for (index, expected) in file.chunks.iter().enumerate() {
        let (offset, length) = file.chunk_range(chunk_size, index)?;
        let mut handle = tokio::fs::File::open(&path).await.ok()?;
        tokio::io::AsyncSeekExt::seek(&mut handle, std::io::SeekFrom::Start(offset))
            .await
            .ok()?;
        let mut reader = SizedReader::new(handle.take(length), length);
        let hash = hash_reader(&mut reader, &mut run.throttle).await.ok()?;
        if &hash != expected {
            return Some(format!("chunk {index} changed or damaged"));
        }
    }
    None
}
