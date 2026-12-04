//! Disposable Steam scan cache. Only for advisory list output, never game resolution.
use super::{manifest_game, scan_with, Budget, Game};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const FILE: &str = "scan-cache-rust-v1.json";
const MAX_BYTES: u64 = 16 * 1024 * 1024;
const TTL: u64 = 6 * 60 * 60;

#[derive(Deserialize, Serialize)]
struct Entry {
    at: u64,
    stamp: Vec<(PathBuf, u64, u32, u64)>,
    game: Game,
}

type Entries = BTreeMap<PathBuf, Entry>;

fn locked(state: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::create_dir_all(state)?;
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(state.join(".scan-cache-rust.lock"))?;
    if !lock.metadata()?.is_file() {
        return Err(io::Error::other("invalid scan cache lock"));
    }
    fs2::FileExt::lock_exclusive(&lock)?;
    Ok(lock)
}

fn stamp(game: &Game, manifest: &Path) -> io::Result<Vec<(PathBuf, u64, u32, u64)>> {
    let mut paths = vec![manifest.to_owned(), game.install_dir.clone()];
    for (index, entry) in fs::read_dir(&game.install_dir)?.enumerate() {
        let entry = entry?;
        if index >= 4096 {
            return Err(io::Error::other("too many scan stamp entries"));
        }
        if entry.file_type()?.is_dir() {
            paths.push(entry.path());
        }
    }
    paths.sort_unstable();
    paths
        .into_iter()
        .map(|path| {
            let meta = path.metadata()?;
            let modified = meta
                .modified()?
                .duration_since(UNIX_EPOCH)
                .map_err(io::Error::other)?;
            Ok((
                path,
                modified.as_secs(),
                modified.subsec_nanos(),
                meta.len(),
            ))
        })
        .collect()
}

fn load(state: &Path) -> Option<Entries> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(state.join(FILE))
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

pub(crate) fn scan(root: &Path, state: &Path, budget: Budget) -> Vec<Game> {
    let Ok(_lock) = locked(state) else {
        return super::scan(root, budget);
    };
    let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
        return super::scan(root, budget);
    };
    let now = now.as_secs();
    let mut old = load(state).unwrap_or_default();
    let mut fresh = Entries::new();
    let games = scan_with(root, |library, manifest| {
        let mut game = manifest_game(library, manifest, root)?;
        let before = stamp(&game, manifest).ok();
        if let (Some(entry), Some(current)) = (old.remove(manifest), before.as_ref()) {
            let cached = &entry.game;
            let eligible = now.checked_sub(entry.at).is_some_and(|age| age < TTL)
                && entry.stamp == *current
                && cached.detection_complete == Some(true)
                && cached.source == game.source
                && cached.appid == game.appid
                && cached.name == game.name
                && cached.install_dir == game.install_dir
                && cached.library == game.library
                && cached.steam_root == game.steam_root
                && cached.proton_prefix == game.proton_prefix
                && cached.proton_tool == game.proton_tool;
            if eligible {
                let game = cached.clone();
                fresh.insert(manifest.to_owned(), entry);
                return Some(game);
            }
        }
        game.detect(budget);
        if let Some(before) = before.filter(|before| {
            game.detection_complete == Some(true)
                && stamp(&game, manifest).is_ok_and(|after| after == *before)
        }) {
            fresh.insert(
                manifest.to_owned(),
                Entry {
                    at: now,
                    stamp: before,
                    game: game.clone(),
                },
            );
        }
        Some(game)
    });
    if let Ok(mut file) = tempfile::NamedTempFile::new_in(state) {
        if serde_json::to_writer(&mut file, &fresh).is_ok()
            && file
                .as_file()
                .metadata()
                .is_ok_and(|meta| meta.len() <= MAX_BYTES)
        {
            let _ = file.persist(state.join(FILE));
        }
    }
    games
}

/// Forget advisory data after any install/rollback, including partial mutations.
pub(crate) fn invalidate(state: &Path) {
    if let Ok(_lock) = locked(state) {
        let _ = fs::remove_file(state.join(FILE));
    }
}
