//! Local model discovery; this module never downloads or writes game files.
use crate::{
    providers::hash_file,
    steam::{Budget, Game},
};
use serde::Serialize;
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub const NAME: &str = "nvngx_dlssnr.dll";
pub const TESTED_SIZE: u64 = 165_840_496;
pub const TESTED_SHA256: &str = "e16bcf15e16e13f527491cdf7845b2fe6521a738d8f7c9c721866a8496e1fc8e";
const PRUNE: &[&str] = &[
    "steamapps",
    "compatdata",
    "shadercache",
    "node_modules",
    ".git",
    ".cache",
    "windows",
    "appdata",
    "program files",
    "program files (x86)",
    "programdata",
    "$recycle.bin",
    "system volume information",
    "temp",
    "tmp",
    "wine",
    "content",
    "paks",
    "movies",
    "audio",
    "textures",
    "shaders",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    Tested,
    Untested,
    UnknownSize,
}

#[derive(Debug, Serialize)]
pub struct Candidate {
    pub path: PathBuf,
    pub size: u64,
    pub sha256: Option<String>,
    pub verdict: Verdict,
    pub inside_game: bool,
}

pub fn mounts(home: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(name) = home.file_name() {
        paths.push(Path::new("/run/media").join(name));
    }
    paths.extend([PathBuf::from("/mnt"), PathBuf::from("/media")]);
    let mut seen = HashSet::new();
    paths
        .into_iter()
        .flat_map(|root| {
            let mut dirs: Vec<_> = fs::read_dir(root)
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect();
            dirs.sort();
            dirs
        })
        .filter(|path| seen.insert(path.clone()))
        .collect()
}

struct Walk {
    left: usize,
    deadline: Instant,
}
impl Walk {
    fn new() -> Self {
        Self {
            left: 6000,
            deadline: Instant::now() + Duration::from_millis(600),
        }
    }
    fn visit(&mut self) -> bool {
        if self.left == 0 || Instant::now() >= self.deadline {
            return false;
        }
        self.left -= 1;
        true
    }
}

fn children(dir: &Path, budget: &mut Walk) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .take_while(|_| budget.visit())
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect()
}

fn walk(root: &Path, depth: usize, cap: usize, prune: bool, budget: &mut Walk) -> Vec<PathBuf> {
    let mut hits = Vec::new();
    let mut stack = vec![(root.to_owned(), 0)];
    while let Some((dir, level)) = stack.pop() {
        if !budget.visit() {
            break;
        }
        if level != 0 || !prune {
            let hit = dir.join(NAME);
            if hit.is_file() {
                hits.push(hit);
                if hits.len() == cap {
                    break;
                }
            }
        }
        if level < depth {
            stack.extend(
                children(&dir, budget)
                    .into_iter()
                    .filter(|child| {
                        !prune || !PRUNE.contains(&basename(child).to_lowercase().as_str())
                    })
                    .map(|child| (child, level + 1)),
            );
        }
    }
    hits
}

fn basename(path: &Path) -> &str {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
}

fn search_volume(root: &Path) -> Vec<PathBuf> {
    let mut budget = Walk::new();
    let tools = root.join("DLSS5-Tools");
    let tool_dirs = children(&tools, &mut budget);
    let root_dirs = children(root, &mut budget);
    let assets = |dirs: &[PathBuf], prefix: &str| -> Vec<PathBuf> {
        dirs.iter()
            .filter(|dir| basename(dir).starts_with(prefix))
            .map(|dir| dir.join(NAME))
            .filter(|path| path.is_file())
            .take(6)
            .collect()
    };
    for (dirs, prefix) in [
        (&tool_dirs[..], "Magpie"),
        (&tool_dirs[..], ""),
        (std::slice::from_ref(&tools), ""),
        (&root_dirs[..], "Magpie"),
        (&root_dirs[..], "DLSS5"),
    ] {
        let result = assets(dirs, prefix);
        if !result.is_empty() {
            return result;
        }
    }
    walk(root, 4, 6, true, &mut budget)
}

pub fn discover(
    cache: &Path,
    game: &Game,
    volumes: impl IntoIterator<Item = PathBuf>,
) -> io::Result<Vec<Candidate>> {
    let mut detected;
    let game = if game.detection_complete.is_none() {
        detected = game.clone();
        detected.detect(Budget::default());
        &detected
    } else {
        game
    };
    let game_root = game.install_dir.canonicalize().ok();
    let mut candidates = Vec::new();
    let mut seen_paths = HashSet::new();
    let mut seen_digests = HashSet::new();
    let mut consider = |candidates: &mut Vec<Candidate>, path: PathBuf| -> io::Result<()> {
        let Ok(stat) = fs::metadata(&path) else {
            return Ok(());
        };
        if !stat.is_file() || !seen_paths.insert(path.to_string_lossy().to_lowercase()) {
            return Ok(());
        }
        let size = stat.len();
        let (sha256, verdict) = if size != TESTED_SIZE {
            (None, Verdict::UnknownSize)
        } else {
            let (hashed_size, digest) = hash_file(&path)?;
            if hashed_size != size {
                return Err(io::Error::other("model size changed during hashing"));
            }
            if !seen_digests.insert(digest.clone()) {
                return Ok(());
            }
            let verdict = if digest == TESTED_SHA256 {
                Verdict::Tested
            } else {
                Verdict::Untested
            };
            (Some(digest), verdict)
        };
        let inside_game = game_root
            .as_ref()
            .is_some_and(|root| path.canonicalize().is_ok_and(|p| p.starts_with(root)));
        candidates.push(Candidate {
            path,
            size,
            sha256,
            verdict,
            inside_game,
        });
        Ok(())
    };
    for path in game
        .nvngx_dlssnr
        .iter()
        .filter(|p| !crate::steam::is_backup_path(p, &game.install_dir))
        .cloned()
        .chain(
            game.launch_exe
                .as_ref()
                .and_then(|p| p.parent())
                .map(|dir| dir.join(NAME)),
        )
        .chain(walk(
            &cache.join("weights"),
            8,
            128,
            false,
            &mut Walk::new(),
        ))
    {
        consider(&mut candidates, path)?;
    }
    for volume in volumes {
        if candidates
            .iter()
            .any(|cand| cand.verdict == Verdict::Tested)
        {
            break;
        }
        if volume.components().any(|part| {
            matches!(
                part.as_os_str().to_string_lossy().to_lowercase().as_str(),
                "$recycle.bin" | "system volume information"
            )
        }) {
            continue;
        }
        for path in search_volume(&volume) {
            consider(&mut candidates, path)?;
        }
    }
    candidates.sort_by_key(|cand| {
        (
            cand.verdict != Verdict::Tested,
            !cand.inside_game,
            cand.path.as_os_str().len(),
        )
    });
    if candidates.is_empty() && game.detection_complete == Some(false) {
        return Err(io::Error::other(format!(
            "model discovery incomplete; absence is not established: {}",
            game.detection_warnings.join("; ")
        )));
    }
    Ok(candidates)
}

/// Stage the exact model observed by discovery before allowing a game write.
pub(crate) fn verified_copy(
    model: &Candidate,
    digest: &str,
    expected_size: u64,
) -> io::Result<tempfile::NamedTempFile> {
    use std::io::Read;
    if model.size != expected_size
        || (model.verdict == Verdict::Tested) != (digest == TESTED_SHA256)
    {
        return Err(io::Error::other("inconsistent model metadata"));
    }
    let mut staged = tempfile::NamedTempFile::new()?;
    io::copy(
        &mut fs::File::open(&model.path)?.take(model.size + 1),
        &mut staged,
    )?;
    let (size, actual) = hash_file(staged.path())?;
    if size != model.size || actual != digest {
        return Err(io::Error::other("model changed since discovery"));
    }
    Ok(staged)
}

pub fn best(candidates: &[Candidate]) -> Option<&Candidate> {
    candidates
        .iter()
        .find(|c| c.verdict == Verdict::Tested)
        .or_else(|| candidates.iter().find(|c| c.verdict == Verdict::Untested))
}
