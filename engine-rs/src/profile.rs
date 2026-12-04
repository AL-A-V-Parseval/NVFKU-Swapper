//! Version-one per-game route state shared with the reference backend.
use crate::providers::one_component;
use serde_json::{Map, Value};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};

fn path(state: &Path, game_key: &str, route: &str) -> io::Result<PathBuf> {
    Ok(state
        .join("profiles")
        .join(one_component(game_key)?)
        .join(format!("{}.json", one_component(route)?)))
}

fn empty() -> Map<String, Value> {
    Map::from_iter([("version".into(), Value::from(1))])
}

pub fn read(state: &Path, game_key: &str, route: &str) -> io::Result<Map<String, Value>> {
    let path = path(state, game_key, route)?;
    Ok(File::open(path)
        .ok()
        .and_then(|file| serde_json::from_reader::<_, Map<String, Value>>(file).ok())
        .filter(|payload| payload.get("version").and_then(Value::as_u64) == Some(1))
        .unwrap_or_else(empty))
}

/// Callers changing a game's files must hold the game transaction lock.
pub fn write(
    state: &Path,
    game_key: &str,
    route: &str,
    mut payload: Map<String, Value>,
) -> io::Result<PathBuf> {
    let target = path(state, game_key, route)?;
    let parent = target.parent().expect("profile path contains parent");
    fs::create_dir_all(parent)?;
    payload.insert("version".into(), Value::from(1));
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut temporary, &payload)?;
    temporary.flush()?;
    temporary.as_file().sync_all()?;
    temporary.persist(&target)?;
    File::open(parent)?.sync_all()?;
    Ok(target)
}
