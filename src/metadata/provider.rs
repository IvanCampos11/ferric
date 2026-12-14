//! How a lookup runs: a list of sources in priority order.
//!
//! * A [`MetadataProvider`] is a primary source. Providers are tried in order
//!   and the first one that finds the game wins; the rest are skipped.
//! * A [`Supplement`] runs afterwards and fills whatever is still empty (or
//!   finds the game when no provider did), unless the provider said its
//!   result is complete.
//! * Artwork sources (also [`Supplement`]s) always run last and may replace
//!   the art found so far.
//!
//! A new source (IGDB, say) implements one of the traits and is added to
//! [`Pipeline::standard`]; the queue, `apply` and the database code don't
//! change.

use async_trait::async_trait;

use super::config::MetadataConfig;
use super::sources::{Console, Pc, WikipediaGaps};
use super::steamgriddb::SteamGridDb;
use super::{Fetched, Target};
use crate::library::Game;

/// What a source gets to work with.
pub struct Context<'a> {
    pub http: &'a reqwest::Client,
    pub game: &'a Game,
    /// The version the game runs on, if it has one.
    pub target: Option<&'a Target>,
}

/// A provider's match.
pub struct Found {
    pub fetched: Fetched,
    /// Skip the supplements: the provider covered what it can.
    pub complete: bool,
}

#[async_trait]
pub trait MetadataProvider: Send + Sync {
    fn name(&self) -> &'static str;

    /// Whether this provider is worth asking for this game.
    fn applies(&self, _ctx: &Context<'_>) -> bool {
        true
    }

    /// `Ok(None)` means the game wasn't found here; an error stops the lookup.
    async fn lookup(&self, ctx: &Context<'_>) -> Result<Option<Found>, String>;
}

#[async_trait]
pub trait Supplement: Send + Sync {
    fn name(&self) -> &'static str;

    /// Fill gaps in `fetched` (creating it if nothing matched before). An
    /// error is logged and ignored: extra details shouldn't fail a lookup.
    async fn fill(&self, ctx: &Context<'_>, fetched: &mut Option<Fetched>) -> Result<(), String>;
}

pub struct Pipeline {
    providers: Vec<Box<dyn MetadataProvider>>,
    supplements: Vec<Box<dyn Supplement>>,
    artwork: Vec<Box<dyn Supplement>>,
}

impl Pipeline {
    /// Console sources first for emulated games, then PC sources, then
    /// Wikipedia for the gaps, then SteamGridDB artwork if it has a key.
    pub fn standard(config: &MetadataConfig) -> Self {
        let mut artwork: Vec<Box<dyn Supplement>> = Vec::new();
        if let Some(key) = config.steamgriddb_key() {
            artwork.push(Box::new(SteamGridDb::new(key)));
        }
        Self::new(
            vec![Box::new(Console), Box::new(Pc)],
            vec![Box::new(WikipediaGaps)],
            artwork,
        )
    }

    pub fn new(
        providers: Vec<Box<dyn MetadataProvider>>,
        supplements: Vec<Box<dyn Supplement>>,
        artwork: Vec<Box<dyn Supplement>>,
    ) -> Self {
        Self {
            providers,
            supplements,
            artwork,
        }
    }

    /// Look the game up. `Ok(None)` means nothing matched.
    pub async fn fetch(&self, ctx: &Context<'_>) -> Result<Option<Fetched>, String> {
        let mut found = self.details(ctx).await?;
        for source in &self.artwork {
            if let Err(error) = source.fill(ctx, &mut found).await {
                tracing::warn!(
                    game = %ctx.game.title,
                    source = source.name(),
                    %error,
                    "artwork lookup failed"
                );
            }
        }
        Ok(found)
    }

    /// Everything from the providers and supplements.
    async fn details(&self, ctx: &Context<'_>) -> Result<Option<Fetched>, String> {
        let mut found = None;
        for provider in &self.providers {
            if !provider.applies(ctx) {
                continue;
            }
            if let Some(hit) = provider.lookup(ctx).await? {
                if hit.complete {
                    return Ok(Some(hit.fetched));
                }
                found = Some(hit.fetched);
                break;
            }
        }
        for supplement in &self.supplements {
            if !found.as_ref().is_none_or(has_gaps) {
                break;
            }
            if let Err(error) = supplement.fill(ctx, &mut found).await {
                tracing::debug!(
                    game = %ctx.game.title,
                    source = supplement.name(),
                    %error,
                    "supplement lookup failed"
                );
            }
        }
        Ok(found)
    }
}

fn has_gaps(fetched: &Fetched) -> bool {
    fetched.description.is_none()
        || fetched.cover.is_none()
        || fetched.developers.is_none()
        || fetched.genres.is_none()
        || fetched.release_date.is_none()
}
