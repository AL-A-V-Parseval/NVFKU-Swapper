mod rollback;
mod writer;
pub use rollback::{rollback, Report};
pub use writer::{install, InstallError, Writer};

use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{self, BufReader};
use std::path::Path;

#[derive(Deserialize)]
struct Manifest {
    id: String,
    game_key: String,
    game_dir: String,
    route: String,
    #[serde(default)]
    created_at: f64,
    #[serde(default)]
    finished: bool,
    #[serde(default)]
    rolled_back: bool,
    #[serde(default)]
    rollback_started: bool,
    #[serde(default)]
    operations: Vec<OperationProgress>,
}

#[derive(Deserialize)]
struct OperationProgress {
    #[serde(default)]
    rollback_done: bool,
}

#[derive(Serialize)]
pub struct Entry {
    id: String,
    game_key: String,
    game_dir: String,
    route: String,
    created_at: f64,
    finished: bool,
    rolled_back: bool,
    rollback_started: bool,
    operations: usize,
}

/// Refuse a new install while a previous journal is unfinished or only partly undone.
/// Call under the game's transaction lock, which must remain held through the install.
pub fn require_no_pending(state: &Path, game_dir: &Path) -> io::Result<()> {
    let canonical = game_dir.canonicalize()?;
    let mut ids = Vec::new();
    for entry in list(state, None)? {
        if (entry.finished && !entry.rollback_started) || entry.rolled_back {
            continue;
        }
        let path = Path::new(&entry.game_dir);
        if normalized_absolute(path)? == canonical
            || path.canonicalize().is_ok_and(|root| root == canonical)
        {
            ids.push(entry.id);
        }
    }
    if ids.is_empty() {
        return Ok(());
    }
    Err(io::Error::other(format!("Incomplete transaction for this game: {}. Run rollback for that journal and resolve any reported failures before retrying.", ids.join(", "))))
}

impl Entry {
    pub fn display(&self) {
        let state = if self.rolled_back {
            "rolled back"
        } else if self.finished {
            "complete"
        } else {
            "incomplete"
        };
        println!(
            "{}  {:<10} {state:<12} {:>3} ops  {}",
            self.id, self.route, self.operations, self.game_dir
        );
    }
}

fn normalized_absolute(path: &Path) -> io::Result<std::path::PathBuf> {
    use std::path::Component;
    let absolute = std::path::absolute(path)?;
    let mut normalized = std::path::PathBuf::new();
    for part in absolute.components() {
        match part {
            Component::ParentDir => {
                normalized.pop();
            }
            Component::CurDir => (),
            other => normalized.push(other),
        }
    }
    Ok(normalized)
}

pub fn list(state: &Path, game_dir: Option<&Path>) -> io::Result<Vec<Entry>> {
    let game_dir = game_dir.map(normalized_absolute).transpose()?;
    let root = state.join("backups");
    let games = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let mut rows = Vec::new();
    // Manifests, not the bounded index.json cache, are authoritative.
    for game in games {
        let game = game?;
        if !game.file_type()?.is_dir() {
            continue;
        }
        for directory in fs::read_dir(game.path())? {
            let directory = directory?;
            if !directory.file_type()?.is_dir() {
                continue;
            }
            let path = directory.path().join("manifest.json");
            let file = match File::open(&path) {
                Ok(file) => file,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err),
            };
            let manifest: Manifest =
                serde_json::from_reader(BufReader::new(file)).map_err(|err| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("{}: {err}", path.display()),
                    )
                })?;
            let matches = match &game_dir {
                Some(filter) => normalized_absolute(Path::new(&manifest.game_dir))? == *filter,
                None => true,
            };
            if !matches {
                continue;
            }
            rows.push(Entry {
                id: manifest.id,
                game_key: manifest.game_key,
                game_dir: manifest.game_dir,
                route: manifest.route,
                created_at: manifest.created_at,
                finished: manifest.finished,
                rolled_back: manifest.rolled_back,
                rollback_started: manifest.rollback_started
                    || manifest.operations.iter().any(|op| op.rollback_done),
                operations: manifest.operations.len(),
            });
        }
    }
    rows.sort_by(|a, b| b.created_at.total_cmp(&a.created_at));
    Ok(rows)
}
