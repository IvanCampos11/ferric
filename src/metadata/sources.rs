//! The built-in sources: console games (Wikipedia + libretro), PC games
//! (PCGamingWiki + Steam), and Wikipedia as a gap filler.
//!
//! Each source implements [`MetadataProvider`] or [`Supplement`]; the order
//! they run in is set in [`Pipeline::standard`].

use async_trait::async_trait;

use super::provider::{Context, Found, MetadataProvider, Supplement};
use super::{
    console_name, download_image, libretro, pcgw, rom_stem, steam, wikipedia, Fetched, Target,
    COVER_WIDTH,
};
use crate::library::Game;

/// Console games: Wikipedia for the text, libretro for box art and a
/// screenshot. Only for versions that run in an emulator.
pub struct Console;

#[async_trait]
impl MetadataProvider for Console {
    fn name(&self) -> &'static str {
        "console"
    }

    fn applies(&self, ctx: &Context<'_>) -> bool {
        ctx.target.is_some_and(|t| t.platform.is_emulated())
    }

    async fn lookup(&self, ctx: &Context<'_>) -> Result<Option<Found>, String> {
        let Some(target) = ctx.target else {
            return Ok(None);
        };
        // A console match is final: the PC sources and the Wikipedia gap fill
        // are skipped.
        Ok(fetch_console(ctx.http, ctx.game, target)
            .await?
            .map(|fetched| Found {
                fetched,
                complete: true,
            }))
    }
}

/// PC games: PCGamingWiki for the page, details and save locations, Steam for
/// the description and artwork.
pub struct Pc;

#[async_trait]
impl MetadataProvider for Pc {
    fn name(&self) -> &'static str {
        "pc"
    }

    async fn lookup(&self, ctx: &Context<'_>) -> Result<Option<Found>, String> {
        Ok(fetch_pc(ctx.http, ctx.game).await?.map(|fetched| Found {
            fetched,
            complete: false,
        }))
    }
}

/// Wikipedia fills what the primary source left empty (or looks the game up
/// when nothing else matched).
pub struct WikipediaGaps;

#[async_trait]
impl Supplement for WikipediaGaps {
    fn name(&self) -> &'static str {
        "wikipedia"
    }

    async fn fill(&self, ctx: &Context<'_>, fetched: &mut Option<Fetched>) -> Result<(), String> {
        let title = fetched
            .as_ref()
            .and_then(|f| f.title.clone())
            .unwrap_or_else(|| ctx.game.title.clone());
        let platform = ctx
            .target
            .map_or("PC", |t| console_name(t.platform.as_str()));
        if let Some(article) = wikipedia::find(
            ctx.http,
            ctx.game.wikipedia_page.as_deref(),
            &title,
            platform,
        )
        .await?
        {
            let fetched = fetched.get_or_insert_with(Fetched::default);
            fill_from_wikipedia(ctx.http, fetched, article).await;
        }
        Ok(())
    }
}

/// Wikipedia (text, cover) and libretro (box art, screenshot).
async fn fetch_console(
    http: &reqwest::Client,
    game: &Game,
    target: &Target,
) -> Result<Option<Fetched>, String> {
    let platform = target.platform.as_str();
    let mut fetched = Fetched::default();
    let article = wikipedia::find(
        http,
        game.wikipedia_page.as_deref(),
        &game.title,
        console_name(platform),
    )
    .await?;
    let found_article = article.is_some();
    // libretro art is the console's own box, so it goes first.
    let stem = rom_stem(&target.launch);
    let title = article
        .as_ref()
        .map_or(game.title.as_str(), |a| a.title.as_str());
    let art = libretro::find(http, platform, stem.as_deref(), title).await;
    let found_art = art.boxart.is_some();
    fetched.cover = art.boxart;
    fetched.banner = art.snap;
    if let Some(article) = article {
        fetched.title = Some(article.title.clone());
        fill_from_wikipedia(http, &mut fetched, article).await;
    }
    Ok((found_article || found_art).then_some(fetched))
}

/// Fill what's still empty from a Wikipedia article.
async fn fill_from_wikipedia(
    http: &reqwest::Client,
    fetched: &mut Fetched,
    article: wikipedia::Article,
) {
    fetched.wikipedia_page = Some(article.page);
    fetched.description = fetched.description.take().or(article.description);
    fetched.developers = fetched.developers.take().or(article.developers);
    fetched.publishers = fetched.publishers.take().or(article.publishers);
    fetched.genres = fetched.genres.take().or(article.genres);
    fetched.release_date = fetched.release_date.take().or(article.release_date);
    if fetched.cover.is_none() {
        if let Some(file) = article.cover_file {
            if let Ok(Some(url)) = wikipedia::image_url(http, &file, COVER_WIDTH).await {
                fetched.cover = download_image(http, &url).await;
            }
        }
    }
}

/// PCGamingWiki and Steam.
async fn fetch_pc(http: &reqwest::Client, game: &Game) -> Result<Option<Fetched>, String> {
    let query = game.pcgamingwiki_page.as_deref().unwrap_or(&game.title);
    let page = pcgw::find_page(http, query).await?;

    let mut fetched = Fetched::default();
    let mut wiki_cover = None;
    if let Some(page) = &page {
        let infobox = pcgw::parse_infobox(&page.wikitext);
        fetched.title = Some(page.title.clone());
        fetched.pcgamingwiki_page = Some(page.title.clone());
        fetched.developers = infobox.developers;
        fetched.publishers = infobox.publishers;
        fetched.genres = infobox.genres;
        fetched.release_date = infobox.release_date;
        fetched.steam_app_id = infobox.steam_app_id;
        fetched.save_locations = pcgw::parse_save_locations(&page.wikitext);
        wiki_cover = infobox.cover_file;
    }

    // An admin-set Steam id wins over the wiki's.
    let steam_app_id = game.steam_app_id.or(fetched.steam_app_id);
    fetched.steam_app_id = steam_app_id;
    let mut found_on_steam = false;
    if let Some(app_id) = steam_app_id {
        if let Some(details) = steam::app_details(http, app_id).await? {
            found_on_steam = true;
            fetched.description = details.description;
            fetched.developers = details.developers.or(fetched.developers);
            fetched.publishers = details.publishers.or(fetched.publishers);
            fetched.genres = details.genres.or(fetched.genres);
            fetched.release_date = details.release_date.or(fetched.release_date);
        }
        fetched.cover = download_image(http, &steam::cover_url(app_id)).await;
        fetched.banner = match download_image(http, &steam::banner_url(app_id)).await {
            Some(bytes) => Some(bytes),
            None => download_image(http, &steam::header_url(app_id)).await,
        };
    }

    if fetched.cover.is_none() {
        if let Some(file) = wiki_cover {
            if let Some(url) = pcgw::image_url(http, &file, COVER_WIDTH).await? {
                fetched.cover = download_image(http, &url).await;
            }
        }
    }

    if page.is_none() && !found_on_steam {
        return Ok(None);
    }
    Ok(Some(fetched))
}
