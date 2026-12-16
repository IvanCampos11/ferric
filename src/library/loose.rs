//! Games stored as single loose files: ROMs and disc images lying directly
//! in a library, or in a sub-folder named after the console (`snes/`,
//! `gamecube/`, …). Each file becomes a game with one version whose files
//! are that file and its companions (the tracks of a `.cue`/`.gdi`, the
//! discs of an `.m3u`).
//!
//! The console comes from the folder's name when it names one, else from
//! the file's extension. Extensions several consoles use (`.iso`, `.cue`,
//! `.chd`, …) need the folder name or an admin's choice.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use sqlx::SqlitePool;

use super::{Platform, Version};
use crate::error::{Error, Result};
use crate::util::is_safe_component;

/// What a file's extension says about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A game file for this console.
    Game(Platform),
    /// A game file, but several consoles use this extension.
    Ambiguous,
    /// Not a game file (or only a companion, like a `.bin` track).
    Other,
}

pub fn kind_of(file_name: &str) -> Kind {
    let Some((_, extension)) = file_name.rsplit_once('.') else {
        return Kind::Other;
    };
    match extension.to_ascii_lowercase().as_str() {
        "nsp" | "xci" | "nsz" | "xcz" => Kind::Game(Platform::Switch),
        "gcm" => Kind::Game(Platform::Gamecube),
        "wbfs" | "wad" => Kind::Game(Platform::Wii),
        "nes" => Kind::Game(Platform::Nes),
        "sfc" | "smc" => Kind::Game(Platform::Snes),
        "z64" | "n64" | "v64" => Kind::Game(Platform::N64),
        "gb" => Kind::Game(Platform::Gb),
        "gbc" => Kind::Game(Platform::Gbc),
        "gba" => Kind::Game(Platform::Gba),
        "nds" => Kind::Game(Platform::Nds),
        "md" | "gen" | "smd" => Kind::Game(Platform::Genesis),
        "pbp" | "cso" => Kind::Game(Platform::Psp),
        "iso" | "cue" | "chd" | "gdi" | "m3u" | "rvz" | "ciso" => Kind::Ambiguous,
        _ => Kind::Other,
    }
}

/// The console a folder is named after (`snes`, `Super Nintendo`,
/// `PlayStation 2`, `gba`, …), if any.
pub fn platform_of_folder(name: &str) -> Option<Platform> {
    let key: String = name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase();
    let platform = match key.as_str() {
        "switch" | "nintendoswitch" | "ns" | "nsw" => Platform::Switch,
        "gamecube" | "gc" | "ngc" | "gcn" | "nintendogamecube" => Platform::Gamecube,
        "wii" | "nintendowii" => Platform::Wii,
        "nes" | "famicom" | "fc" | "nintendoentertainmentsystem" => Platform::Nes,
        "snes"
        | "sfc"
        | "superfamicom"
        | "supernintendo"
        | "supernes"
        | "supernintendoentertainmentsystem" => Platform::Snes,
        "n64" | "nintendo64" => Platform::N64,
        "gb" | "gameboy" => Platform::Gb,
        "gbc" | "gameboycolor" | "gameboycolour" => Platform::Gbc,
        "gba" | "gameboyadvance" => Platform::Gba,
        "nds" | "ds" | "nintendods" => Platform::Nds,
        "genesis" | "megadrive" | "md" | "segagenesis" | "segamegadrive" => Platform::Genesis,
        "ps1" | "psx" | "ps" | "playstation" | "playstation1" | "sonyplaystation" => Platform::Ps1,
        "ps2" | "playstation2" => Platform::Ps2,
        "psp" | "playstationportable" => Platform::Psp,
        _ => return None,
    };
    Some(platform)
}

/// A game's title from its file name: no extension, no `(region)` or
/// `[tag]` groups, underscores as spaces.
pub fn title_from_file(file_name: &str) -> String {
    let stem = match file_name.rfind('.') {
        Some(index) if index > 0 => &file_name[..index],
        _ => file_name,
    };
    let mut title = String::new();
    let mut depth = 0usize;
    for c in stem.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            _ if depth == 0 => title.push(if c == '_' { ' ' } else { c }),
            _ => {}
        }
    }
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let title = title.trim_end_matches([' ', '-', ',']).trim().to_string();
    if title.is_empty() {
        stem.trim().to_string()
    } else {
        title
    }
}

/// One game found as a loose file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The game file, relative to the folder it was found in.
    pub file: String,
    /// It and its companions, sorted.
    pub files: Vec<String>,
    /// `None`: the extension is ambiguous and the folder names no console.
    pub platform: Option<Platform>,
    pub title: String,
    /// Companions the game file lists but that aren't there.
    pub missing: Vec<String>,
}

impl Found {
    /// The launch command: the file, quoted if it has spaces.
    pub fn launch_command(&self) -> String {
        if self.file.contains(char::is_whitespace) {
            format!("\"{}\"", self.file)
        } else {
            self.file.clone()
        }
    }
}

const MAX_LIST_BYTES: u64 = 256 * 1024;

/// Files a `.cue`, `.gdi` or `.m3u` refers to, relative to `dir` (only
/// plain relative paths are kept).
fn referenced_files(dir: &Path, file: &str) -> Vec<String> {
    let lower = file.to_ascii_lowercase();
    let is_list = [".cue", ".gdi", ".m3u"]
        .iter()
        .any(|extension| lower.ends_with(extension));
    let Some(path) = is_list
        .then(|| super::manifest::resolve(dir, file))
        .flatten()
    else {
        return Vec::new();
    };
    let text = match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() && metadata.len() <= MAX_LIST_BYTES => {
            std::fs::read(&path).unwrap_or_default()
        }
        _ => return Vec::new(),
    };
    let text = String::from_utf8_lossy(&text);
    let base = file.rsplit_once('/').map(|(base, _)| base);
    let names: Vec<String> = if lower.ends_with(".cue") {
        text.lines().filter_map(cue_file).collect()
    } else if lower.ends_with(".gdi") {
        text.lines().skip(1).filter_map(gdi_file).collect()
    } else {
        text.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(str::to_string)
            .collect()
    };
    names
        .into_iter()
        .filter_map(|name| {
            let name = name.trim().replace('\\', "/");
            let joined = match base {
                Some(base) => format!("{base}/{name}"),
                None => name,
            };
            joined.split('/').all(is_safe_component).then_some(joined)
        })
        .collect()
}

/// `FILE "Sky Pilot (Track 1).bin" BINARY` → the file name.
fn cue_file(line: &str) -> Option<String> {
    let rest = line.trim().strip_prefix("FILE")?.trim_start();
    if let Some(quoted) = rest.strip_prefix('"') {
        return quoted.split('"').next().map(str::to_string);
    }
    rest.split_whitespace().next().map(str::to_string)
}

/// `1 0 4 2352 "track01.bin" 0` (quotes optional) → the file name.
fn gdi_file(line: &str) -> Option<String> {
    if let Some((_, rest)) = line.split_once('"') {
        return rest.split('"').next().map(str::to_string);
    }
    line.split_whitespace().nth(4).map(str::to_string)
}

/// A file and everything it refers to, recursively (an `.m3u` lists `.cue`
/// files that list tracks).
fn with_companions(dir: &Path, file: &str) -> BTreeSet<String> {
    let mut all = BTreeSet::from([file.to_string()]);
    let mut queue = vec![(file.to_string(), 0)];
    while let Some((current, depth)) = queue.pop() {
        if depth >= 3 {
            continue;
        }
        for name in referenced_files(dir, &current) {
            if all.insert(name.clone()) {
                queue.push((name, depth + 1));
            }
        }
    }
    all
}

fn is_regular_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
}

/// The games lying loose in `dir` (not in its sub-folders). `folder_platform`
/// is the console `dir` is named after, if any. Blocking.
pub fn find(dir: &Path, folder_platform: Option<Platform>) -> io::Result<Vec<Found>> {
    let mut candidates = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        // DirEntry::file_type does not follow symlinks.
        if !entry.file_type()?.is_file() {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.starts_with('.') || name.contains('"') || !is_safe_component(&name) {
            continue;
        }
        let kind = kind_of(&name);
        if kind != Kind::Other {
            candidates.push((name, kind));
        }
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0));

    // Files another game file refers to (discs of an .m3u, a .cue's tracks)
    // aren't games of their own.
    let mut claimed = BTreeSet::new();
    let mut groups = Vec::new();
    for (name, kind) in &candidates {
        let files = with_companions(dir, name);
        claimed.extend(files.iter().filter(|file| *file != name).cloned());
        groups.push((name, *kind, files));
    }

    let mut found = Vec::new();
    for (name, kind, files) in groups {
        if claimed.contains(name) {
            continue;
        }
        let platform = folder_platform.or(match kind {
            Kind::Game(platform) => Some(platform),
            _ => None,
        });
        let missing = files
            .iter()
            .filter(|file| {
                super::manifest::resolve(dir, file).is_none_or(|path| !is_regular_file(&path))
            })
            .cloned()
            .collect();
        found.push(Found {
            file: name.clone(),
            title: title_from_file(name),
            files: files.into_iter().collect(),
            platform,
            missing,
        });
    }
    Ok(found)
}

/// Folders of a library that can hold loose games: the library itself
/// (`""`, named after a console if its own folder name says so) and its
/// sub-folders named after a console. Blocking.
pub fn game_folders(library: &Path) -> io::Result<Vec<(String, Option<Platform>)>> {
    let own = library
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(platform_of_folder);
    let mut folders = vec![(String::new(), own)];
    for name in super::scan::list_subdirs(library)? {
        if let Some(platform) = platform_of_folder(&name) {
            folders.push((name, Some(platform)));
        }
    }
    Ok(folders)
}

/// Whether a library sub-folder is a console folder holding loose games
/// (so it isn't listed as a game folder to import). Blocking.
pub fn is_console_folder(library: &Path, name: &str) -> bool {
    platform_of_folder(name).is_some()
        && find(&library.join(name), None).is_ok_and(|found| !found.is_empty())
}

/// `loose_dir` ("" or `a/b`) inside the library, checked component by
/// component.
pub fn dir_in_library(library: &Path, loose_dir: &str) -> Result<PathBuf> {
    if loose_dir.is_empty() {
        return Ok(library.to_path_buf());
    }
    super::manifest::resolve(library, loose_dir)
        .ok_or_else(|| Error::Internal("unsafe game folder in database".into()))
}

/// The key a loose game is stored under in `games.folder`: its file's path
/// inside the library.
pub fn folder_key(loose_dir: &str, file: &str) -> String {
    if loose_dir.is_empty() {
        file.to_string()
    } else {
        format!("{loose_dir}/{file}")
    }
}

/// The files of a loose-file version, if it is one.
pub fn source_files(version: &Version) -> Option<Vec<String>> {
    version
        .source_files
        .as_deref()
        .map(|json| serde_json::from_str(json).unwrap_or_default())
}

/// Every file the versions of a loose-file game use.
pub async fn game_files(pool: &SqlitePool, game_id: &str) -> Result<Vec<String>> {
    let lists: Vec<String> = sqlx::query_scalar(
        "SELECT source_files FROM game_versions WHERE game_id = ? AND source_files IS NOT NULL",
    )
    .bind(game_id)
    .fetch_all(pool)
    .await?;
    let mut files = BTreeSet::new();
    for list in lists {
        files.extend(serde_json::from_str::<Vec<String>>(&list).unwrap_or_default());
    }
    Ok(files.into_iter().collect())
}

/// Delete these files (relative to `dir`); ones already gone are fine.
pub async fn remove_files(dir: &Path, files: &[String]) -> io::Result<()> {
    for file in files {
        let Some(path) = super::manifest::resolve(dir, file) else {
            continue;
        };
        match tokio::fs::symlink_metadata(&path).await {
            Ok(metadata) if metadata.is_file() => tokio::fs::remove_file(&path).await?,
            _ => {}
        }
    }
    Ok(())
}

/// Whether a version's files are (still) on disk: its folder, or for a
/// loose-file version its game file.
pub async fn files_on_disk(
    config: &crate::config::Config,
    game: &super::Game,
    version: &Version,
) -> bool {
    let Ok(root) = super::version_root(config, game, version) else {
        return false;
    };
    match source_files(version) {
        Some(files) => files.first().is_some_and(|_| {
            files
                .iter()
                .filter_map(|file| super::manifest::resolve(&root, file))
                .any(|path| is_regular_file(&path))
        }),
        None => super::scan::is_real_dir(&root).await,
    }
}

/// Delete a version's files from disk: its folder, or for a loose-file
/// version only its own files.
pub async fn remove_from_disk(
    config: &crate::config::Config,
    game: &super::Game,
    version: &Version,
) -> Result<()> {
    let root = super::version_root(config, game, version)?;
    match source_files(version) {
        Some(files) => remove_files(&root, &files).await?,
        None if super::scan::is_real_dir(&root).await => tokio::fs::remove_dir_all(&root).await?,
        None => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions_and_folders() {
        assert_eq!(kind_of("Sky Pilot (USA).sfc"), Kind::Game(Platform::Snes));
        assert_eq!(kind_of("SKY.GBA"), Kind::Game(Platform::Gba));
        assert_eq!(kind_of("Sky Pilot.nsp"), Kind::Game(Platform::Switch));
        assert_eq!(kind_of("Sky Pilot.iso"), Kind::Ambiguous);
        assert_eq!(kind_of("Sky Pilot.chd"), Kind::Ambiguous);
        assert_eq!(kind_of("Sky Pilot (Track 1).bin"), Kind::Other);
        assert_eq!(kind_of("readme.txt"), Kind::Other);
        assert_eq!(kind_of("noextension"), Kind::Other);

        assert_eq!(platform_of_folder("switch"), Some(Platform::Switch));
        assert_eq!(platform_of_folder("GameCube"), Some(Platform::Gamecube));
        assert_eq!(platform_of_folder("Super Nintendo"), Some(Platform::Snes));
        assert_eq!(platform_of_folder("PlayStation 2"), Some(Platform::Ps2));
        assert_eq!(platform_of_folder("psx"), Some(Platform::Ps1));
        assert_eq!(platform_of_folder("Mega Drive"), Some(Platform::Genesis));
        assert_eq!(platform_of_folder("Sky Pilot"), None);
        assert_eq!(platform_of_folder("windows"), None);
    }

    #[test]
    fn titles_drop_regions_and_tags() {
        assert_eq!(title_from_file("Sky Pilot (USA).sfc"), "Sky Pilot");
        assert_eq!(
            title_from_file("Sky Pilot 2 - Cloud Run (Europe) (En,Fr) [!].gba"),
            "Sky Pilot 2 - Cloud Run"
        );
        assert_eq!(title_from_file("Moss_Garden_[v1.0].nsp"), "Moss Garden");
        assert_eq!(title_from_file("(Proto).nes"), "(Proto)");
    }

    #[test]
    fn launch_command_quotes_spaces() {
        let found = |file: &str| Found {
            file: file.into(),
            files: vec![file.into()],
            platform: None,
            title: String::new(),
            missing: Vec::new(),
        };
        assert_eq!(found("sky.gba").launch_command(), "sky.gba");
        assert_eq!(
            found("Sky Pilot (USA).gba").launch_command(),
            "\"Sky Pilot (USA).gba\""
        );
        let command = found("Sky Pilot (USA).gba").launch_command();
        assert_eq!(super::super::program_path(&command), "Sky Pilot (USA).gba");
        assert!(super::super::validate_command(&command).is_ok());
    }

    #[test]
    fn finds_games_with_their_companions() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, body: &str| std::fs::write(dir.path().join(name), body).unwrap();
        write("Sky Pilot (USA).sfc", "rom");
        write("notes.txt", "x");
        write(
            "Moss Garden (Disc 1).cue",
            "FILE \"Moss Garden (Disc 1).bin\" BINARY\n  TRACK 01 MODE2/2352\n",
        );
        write("Moss Garden (Disc 1).bin", "d1");
        write(
            "Moss Garden (Disc 2).cue",
            "FILE \"Moss Garden (Disc 2).bin\" BINARY\n",
        );
        write("Moss Garden (Disc 2).bin", "d2");
        write(
            "Moss Garden.m3u",
            "# discs\nMoss Garden (Disc 1).cue\nMoss Garden (Disc 2).cue\n",
        );
        write(
            "Tide Runner.gdi",
            "2\n1 0 4 2352 track01.bin 0\n2 600 0 2352 \"track 02.raw\" 0\n",
        );
        write("track01.bin", "t1");
        write("Lost Signal.cue", "FILE \"Lost Signal.bin\" BINARY\n");
        write("Hidden.iso", "iso");

        let found = find(dir.path(), None).unwrap();
        let names: Vec<_> = found.iter().map(|f| f.file.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "Hidden.iso",
                "Lost Signal.cue",
                "Moss Garden.m3u",
                "Sky Pilot (USA).sfc",
                "Tide Runner.gdi"
            ]
        );

        let moss = &found[2];
        assert_eq!(moss.title, "Moss Garden");
        assert_eq!(moss.platform, None);
        assert_eq!(
            moss.files,
            vec![
                "Moss Garden (Disc 1).bin",
                "Moss Garden (Disc 1).cue",
                "Moss Garden (Disc 2).bin",
                "Moss Garden (Disc 2).cue",
                "Moss Garden.m3u"
            ]
        );
        assert!(moss.missing.is_empty());

        let sky = &found[3];
        assert_eq!(sky.platform, Some(Platform::Snes));
        assert_eq!(sky.files, vec!["Sky Pilot (USA).sfc"]);

        assert_eq!(found[1].missing, vec!["Lost Signal.bin"]);
        assert_eq!(found[4].missing, vec!["track 02.raw"]);

        // A console folder decides ambiguous extensions.
        let in_ps1 = find(dir.path(), Some(Platform::Ps1)).unwrap();
        assert!(in_ps1.iter().all(|f| f.platform == Some(Platform::Ps1)));
    }

    #[test]
    fn console_folders_of_a_library() {
        let root = tempfile::tempdir().unwrap();
        let library = root.path().join("gba");
        std::fs::create_dir_all(library.join("snes")).unwrap();
        std::fs::create_dir_all(library.join("Sky Pilot/1.0")).unwrap();
        std::fs::write(library.join("snes/Moss Garden.sfc"), "rom").unwrap();

        let folders = game_folders(&library).unwrap();
        assert_eq!(
            folders,
            vec![
                (String::new(), Some(Platform::Gba)),
                ("snes".to_string(), Some(Platform::Snes))
            ]
        );
        assert!(is_console_folder(&library, "snes"));
        assert!(!is_console_folder(&library, "Sky Pilot"));
        assert!(dir_in_library(&library, "../x").is_err());
        assert_eq!(
            dir_in_library(&library, "snes").unwrap(),
            library.join("snes")
        );
        assert_eq!(folder_key("snes", "a.sfc"), "snes/a.sfc");
        assert_eq!(folder_key("", "a.sfc"), "a.sfc");
    }
}
