//! Game artwork (covers and banners).

use std::collections::HashMap;

use super::sample::DAMAGED_IN_BUCKET;
use super::throttle::hash_reader;
use super::Run;
use crate::error::Result;

pub(super) async fn check_artwork(run: &mut Run<'_>) -> Result<()> {
    let names: Vec<(String, String)> = sqlx::query_as(
        "SELECT cover_image, title FROM games WHERE cover_image IS NOT NULL
         UNION ALL SELECT banner_image, title FROM games WHERE banner_image IS NOT NULL",
    )
    .fetch_all(&run.state.pool)
    .await?;
    let mut by_name: HashMap<String, String> = HashMap::new();
    for (name, title) in names {
        by_name.entry(name).or_insert(title);
    }
    for (name, title) in by_name {
        if !crate::assets::is_valid_name(&name) {
            continue;
        }
        run.report.artwork += 1;
        let expected = name.split('.').next().unwrap_or_default().to_string();
        let mut problem = Some("missing from every store".to_string());
        for store in run.state.stores.artwork_search_order() {
            if store.problem().is_some() {
                continue;
            }
            let key = format!("assets/{name}");
            if store.is_local() {
                if let Some(mut reader) = store.get(&key).await? {
                    let actual = hash_reader(&mut reader, &mut run.throttle).await?;
                    problem = (actual != expected).then(|| "damaged".to_string());
                    break;
                }
            } else if store.exists(&key).await? {
                problem = None;
                if run.sampler.pick() {
                    if let Some(mut reader) = store.get(&key).await? {
                        let actual = run.sample_hash(&mut reader).await?;
                        problem = (actual != expected).then(|| DAMAGED_IN_BUCKET.to_string());
                    }
                }
                break;
            }
        }
        if let Some(problem) = problem {
            run.issue(
                "artwork",
                &name,
                format!("Artwork of {title}"),
                format!("{problem}; upload it again on the game's Artwork tab"),
            );
        }
    }
    Ok(())
}
