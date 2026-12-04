//! Unified Steam library discovery and manual folder registration.
use crate::steam::{self, Budget, Game};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

pub fn expand_home(path: &str, home: &Path) -> PathBuf {
    match path {
        "~" => home.to_owned(),
        other => other
            .strip_prefix("~/")
            .map_or_else(|| PathBuf::from(other), |p| home.join(p)),
    }
}

pub fn discover_steam(home: &Path) -> Option<PathBuf> {
    [
        ".local/share/Steam",
        ".steam/steam",
        ".steam/root",
        ".var/app/com.valvesoftware.Steam/data/Steam",
    ]
    .into_iter()
    .map(|p| home.join(p))
    .find(|p| p.join("steamapps").is_dir())
}

pub fn folder_paths(state: &Path) -> Vec<String> {
    read_folders(state).unwrap_or_default()
}

fn read_folders(state: &Path) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    #[derive(serde::Deserialize)]
    struct Document {
        version: u32,
        folders: Vec<serde_json::Value>,
    }
    let bytes = match fs::read(state.join("added-games.json")) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let doc: Document = serde_json::from_slice(&bytes)?;
    if doc.version != 1 {
        return Err(format!("unsupported added-games version: {}", doc.version).into());
    }
    Ok(doc
        .folders
        .iter()
        .filter_map(|item| item.as_str().map(str::to_owned))
        .collect())
}

fn update_folders<T>(
    state: &Path,
    update: impl FnOnce(&mut Vec<String>) -> (bool, T),
) -> Result<T, Box<dyn std::error::Error>> {
    use std::io::Write;
    fs::create_dir_all(state)?;
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(state.join("added-games.lock"))?;
    fs2::FileExt::lock_exclusive(&lock)?;
    let mut folders = read_folders(state)?;
    let (changed, result) = update(&mut folders);
    if changed {
        let mut tmp = tempfile::NamedTempFile::new_in(state)?;
        serde_json::to_writer_pretty(
            &mut tmp,
            &serde_json::json!({"version": 1, "folders": folders}),
        )?;
        tmp.write_all(b"\n")?;
        tmp.as_file().sync_all()?;
        tmp.persist(state.join("added-games.json"))?;
    }
    Ok(result)
}

pub fn add_folder(state: &Path, folder: PathBuf) -> Result<Game, Box<dyn std::error::Error>> {
    let game = from_folder(folder.clone())
        .ok_or_else(|| format!("{} is not a readable directory", folder.display()))?;
    if game.launch_exe.is_none() {
        return Err(format!("no executable found in {}", folder.display()).into());
    }
    let entry = folder
        .to_str()
        .ok_or("game directory path is not UTF-8")?
        .to_owned();
    update_folders(state, |folders| {
        if folders.contains(&entry) {
            (false, ())
        } else {
            folders.push(entry);
            (true, ())
        }
    })?;
    Ok(game)
}

pub fn remove_folder(state: &Path, folder: &Path) -> Result<bool, Box<dyn std::error::Error>> {
    let folder = folder.to_str().ok_or("game directory path is not UTF-8")?;
    update_folders(state, |folders| {
        let before = folders.len();
        folders.retain(|entry| entry != folder);
        let removed = folders.len() != before;
        (removed, removed)
    })
}

pub fn from_folder(folder: PathBuf) -> Option<Game> {
    if !folder.is_dir() {
        return None;
    }
    let canonical = folder.canonicalize().ok()?;
    let digest = format!("{:x}", Sha256::digest(canonical.to_str()?.as_bytes()));
    let mut game = Game {
        appid: format!("folder-{}", &digest[..12]),
        name: folder
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        library: folder
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .to_owned(),
        steam_root: folder.clone(),
        install_dir: folder,
        source: "folder",
        ..Game::default()
    };
    game.detect(Budget::default());
    Some(game)
}

pub fn scan(root: Option<&Path>, state: &Path, home: &Path) -> Vec<Game> {
    let steam_games = root.map(|path| steam::scan(path, Budget::default()));
    with_manual(steam_games, state, home)
}

/// Cache is advisory and used only by the `scan` command.
pub fn scan_cached(root: Option<&Path>, state: &Path, home: &Path) -> Vec<Game> {
    let steam_games = root.map(|path| steam::scan_cache::scan(path, state, Budget::default()));
    with_manual(steam_games, state, home)
}

fn with_manual(steam_games: Option<Vec<Game>>, state: &Path, home: &Path) -> Vec<Game> {
    let mut games = steam_games.unwrap_or_default();
    games.extend(
        folder_paths(state)
            .into_iter()
            .filter_map(|entry| from_folder(expand_home(&entry, home))),
    );
    games.sort_by_cached_key(|game| game.name.to_lowercase());
    games
}

pub fn resolve(root: Option<&Path>, state: &Path, home: &Path, needle: &str) -> Option<Game> {
    let appid = needle.strip_prefix("steam-").unwrap_or(needle);
    if let Some(root) =
        root.filter(|_| !appid.is_empty() && appid.bytes().all(|b| b.is_ascii_digit()))
    {
        for library in steam::libraries(root) {
            let path = library
                .join("steamapps")
                .join(format!("appmanifest_{appid}.acf"));
            if let Some(game) = steam::scan_manifest(&library, &path, root, Budget::default())
                .filter(|g| !steam::is_non_game(g))
            {
                return Some(game);
            }
        }
    }
    let games = scan(root, state, home);
    let name = needle.to_lowercase();
    let index = games
        .iter()
        .position(|g| g.appid == needle)
        .or_else(|| games.iter().position(|g| g.name.to_lowercase() == name))
        .or_else(|| {
            games
                .iter()
                .position(|g| g.name.to_lowercase().contains(&name))
        })?;
    games.into_iter().nth(index)
}

// Preserve the reference filter's viability heuristic. A1 includes Vulkan
// in scan's advisory filter; its actual plan blocks Vulkan-only installs.
pub fn routable(game: &Game) -> bool {
    a1_advisory_viable(game) || a2_advisory_viable(game)
}

pub fn a1_advisory_viable(game: &Game) -> bool {
    game.bitness != Some(32) && game.rendering_api.is_some()
}

pub fn a2_advisory_viable(game: &Game) -> bool {
    game.bitness == Some(64)
        && matches!(game.rendering_api, Some("DirectX 11" | "DirectX 12"))
        && (!game.native_dlss.is_empty() || !game.nvngx_dlssnr.is_empty())
}
