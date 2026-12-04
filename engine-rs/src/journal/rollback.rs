//! Restore operations from Python or Rust version-1 journals.
#[cfg(test)]
#[path = "rollback_tests.rs"]
mod tests;
use super::writer::fingerprint;
use crate::{providers::hash_file, transaction::GameLock};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    fs::{self, File},
    io,
    os::unix::fs::{symlink, PermissionsExt},
    path::{Component, Path, PathBuf},
};

#[derive(Debug, Serialize)]
pub struct Report {
    pub ok: bool,
    pub report: Vec<String>,
    pub failed: Vec<String>,
}
impl Report {
    pub fn error(message: String) -> Self {
        Self {
            ok: false,
            report: vec![],
            failed: vec![message],
        }
    }
    fn fail(&mut self, message: String) {
        self.ok = false;
        self.failed.push(message.clone());
        self.report.push(message);
    }
}

#[derive(Deserialize)]
struct Operation {
    kind: String,
    path: PathBuf,
    backup: Option<PathBuf>,
    sha256: Option<String>,
    size: Option<u64>,
    mode: Option<u32>,
    note: Option<String>,
    pre_image: Option<String>,
    post_image: Option<String>,
    #[serde(default)]
    rollback_done: bool,
    #[serde(default)]
    external: bool,
    #[serde(default)]
    steam_config: bool,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}
fn segment(path: &Path) -> bool {
    matches!(path.components().next(), Some(Component::Normal(name)) if name == path.as_os_str())
}

fn read_manifest(path: &Path, id: &str) -> io::Result<Map<String, Value>> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(invalid("manifest is not a regular file"));
    }
    let data: Map<String, Value> = serde_json::from_reader(io::BufReader::new(File::open(path)?))?;
    if data.get("version").is_some_and(|v| v.as_u64() != Some(1))
        || data.get("id").and_then(Value::as_str) != Some(id)
        || data
            .get("game_key")
            .and_then(Value::as_str)
            .map(std::ffi::OsStr::new)
            != path.ancestors().nth(2).and_then(Path::file_name)
    {
        return Err(invalid(
            "journal identity or version does not match its path",
        ));
    }
    Ok(data)
}

fn flush(path: &Path, data: &Map<String, Value>) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid("manifest has no parent"))?;
    let mut output = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut output, data)?;
    output.as_file().sync_all()?;
    output.persist(path)?;
    File::open(parent)?.sync_all()
}

pub fn rollback(state: &Path, id: &str, steam_root: Option<&Path>) -> io::Result<Report> {
    rollback_from(state, id, steam_root, Path::new("/proc"))
}

fn rollback_from(
    state: &Path,
    id: &str,
    steam_root: Option<&Path>,
    proc_root: &Path,
) -> io::Result<Report> {
    if !segment(Path::new(id)) {
        return Err(invalid("invalid journal ID"));
    }
    let root = state.join("backups");
    let not_found = || io::Error::new(io::ErrorKind::NotFound, format!("no journal {id}"));
    let entries = fs::read_dir(&root).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            not_found()
        } else {
            e
        }
    })?;
    let mut path = None;
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() || entry.file_name() == ".locks" {
            continue;
        }
        let directory = entry.path().join(id);
        match fs::symlink_metadata(&directory) {
            Ok(meta) if meta.is_dir() => (),
            Ok(_) => return Err(invalid("unsafe journal directory")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        }
        let candidate = directory.join("manifest.json");
        if !candidate
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_file())
        {
            match candidate.symlink_metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
                Ok(_) => return Err(invalid("manifest is not a regular file")),
            }
        }
        if path.replace(candidate).is_some() {
            return Err(invalid("ambiguous journal ID"));
        }
    }
    let path = path.ok_or_else(not_found)?;
    let initial = read_manifest(&path, id)?;
    let game = initial
        .get("game_dir")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("missing game directory"))?;
    let guard = GameLock::acquire(state, Path::new(game))?;
    let journal_dir = path.parent().expect("located manifest");
    let canonical_dir = journal_dir.canonicalize()?;
    if canonical_dir.parent().and_then(Path::parent) != Some(guard.backups())
        || canonical_dir.file_name() != Some(id.as_ref())
        || canonical_dir.parent().and_then(Path::file_name)
            != journal_dir.parent().and_then(Path::file_name)
    {
        return Err(invalid("journal path changed during lock acquisition"));
    }
    rollback_locked(&canonical_dir, id, &guard, steam_root, proc_root)
}

pub(super) fn rollback_locked(
    directory: &Path,
    id: &str,
    guard: &GameLock,
    steam_root: Option<&Path>,
    proc_root: &Path,
) -> io::Result<Report> {
    if directory.canonicalize()? != directory
        || directory.parent().and_then(Path::parent) != Some(guard.backups())
        || directory.file_name() != Some(id.as_ref())
    {
        return Err(invalid("unsafe journal directory under transaction lock"));
    }
    let path = directory.join("manifest.json");
    let mut data = read_manifest(&path, id)?;
    if data.get("game_dir").and_then(Value::as_str).map(Path::new) != Some(guard.game_dir()) {
        return Err(invalid(
            "journal game directory changed or is not canonical",
        ));
    }
    let mut report = Report {
        ok: true,
        report: vec![],
        failed: vec![],
    };
    if data.get("rolled_back") == Some(&Value::Bool(true)) {
        report.report.push("already rolled back".into());
        return Ok(report);
    }
    let operations: Vec<Operation> = serde_json::from_value(
        data.get("operations")
            .cloned()
            .unwrap_or_else(|| Value::Array(vec![])),
    )?;
    let external = External {
        state: guard.state(),
        steam_root,
        proc_root,
        game_key: data
            .get("game_key")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("missing game key"))?
            .to_owned(),
        route: data
            .get("route")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
    };
    data.insert("rollback_started".into(), true.into());
    if let Err(e) = flush(&path, &data) {
        report.fail(format!("FAILED to save rollback intent: {e}"));
        return Ok(report);
    }
    for (index, op) in operations.iter().enumerate().rev() {
        if op.rollback_done {
            continue;
        }
        match undo(op, &operations, guard, directory, &external) {
            Ok(message) => report.report.push(message),
            Err(e) => {
                report.fail(format!("FAILED to undo {}: {e}", op.path.display()));
                break;
            }
        }
        data.get_mut("operations").expect("operation array")[index]["rollback_done"] = true.into();
        if let Err(e) = flush(&path, &data) {
            report.fail(format!(
                "FAILED to save rollback checkpoint for {}: {e}",
                op.path.display()
            ));
            break;
        }
    }
    data.insert("rolled_back".into(), report.ok.into());
    if let Err(e) = flush(&path, &data) {
        report.fail(format!("FAILED to save rollback progress: {e}"));
    }
    crate::steam::scan_cache::invalidate(guard.state());
    Ok(report)
}

pub(super) fn scoped(root: &Path, target: &Path) -> io::Result<()> {
    let relative = target
        .strip_prefix(root)
        .map_err(|_| invalid("path escapes its root"))?;
    let mut parts = relative.components().peekable();
    if parts.peek().is_none() {
        return Err(invalid("path is the root itself"));
    }
    let mut cursor = root.to_owned();
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            return Err(invalid("unsafe path component"));
        };
        cursor.push(name);
        if parts.peek().is_some() {
            match fs::symlink_metadata(&cursor) {
                Ok(meta) if meta.is_dir() => (),
                Ok(_) => return Err(invalid("symlink or non-directory parent")),
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

enum PreImage {
    File(PathBuf, String),
    Link(String),
}
impl PreImage {
    fn fingerprint(&self) -> String {
        match self {
            Self::File(_, digest) => format!("sha256:{digest}"),
            Self::Link(link) => format!("symlink:{link}"),
        }
    }
}

fn preimage(op: &Operation, journal: &Path) -> io::Result<Option<PreImage>> {
    let Some(relative) = &op.backup else {
        return Ok(None);
    };
    if relative.is_absolute() || !relative.starts_with("files") {
        return Err(invalid("unsafe backup path"));
    }
    let path = journal.join(relative);
    scoped(journal, &path)?;
    let meta = fs::symlink_metadata(&path)?;
    let mut marker = path.as_os_str().to_owned();
    marker.push(".symlink");
    let marker = PathBuf::from(marker);
    let marker_exists = match marker.symlink_metadata() {
        Ok(meta) if meta.is_file() => true,
        Ok(_) => return Err(invalid("invalid symlink marker")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(e),
    };
    let result = if marker_exists
        || meta.is_symlink()
        || op
            .pre_image
            .as_deref()
            .is_some_and(|s| s.starts_with("symlink:"))
    {
        if !marker_exists {
            return Err(invalid("MISSING symlink pre-image marker"));
        }
        let target = if meta.is_symlink() {
            fs::read_link(&path)?
                .into_os_string()
                .into_string()
                .map_err(|_| invalid("non-UTF-8 link"))?
        } else if meta.is_file() {
            fs::read_to_string(&path)?
        } else {
            return Err(invalid("invalid symlink pre-image"));
        };
        if target.is_empty() || target.contains('\0') || target != fs::read_to_string(marker)? {
            return Err(invalid("symlink pre-image/marker changed"));
        }
        PreImage::Link(target)
    } else {
        if !meta.is_file() {
            return Err(invalid("pre-image is not a regular file"));
        }
        let (size, digest) = hash_file(&path)?;
        if op.size.is_some_and(|s| s != size) || op.sha256.as_ref().is_some_and(|s| s != &digest) {
            return Err(invalid("pre-image size or checksum changed"));
        }
        PreImage::File(path, digest)
    };
    if op
        .pre_image
        .as_ref()
        .is_some_and(|p| p != &result.fingerprint())
    {
        return Err(invalid("pre-image fingerprint changed"));
    }
    Ok(Some(result))
}

struct External<'a> {
    state: &'a Path,
    steam_root: Option<&'a Path>,
    proc_root: &'a Path,
    game_key: String,
    route: String,
}

impl External<'_> {
    fn check(&self, op: &Operation) -> io::Result<()> {
        let target = &op.path;
        if !op.external || !matches!(op.kind.as_str(), "created" | "replaced") {
            return Err(invalid("invalid external operation"));
        }
        if op.steam_config {
            let root = self
                .steam_root
                .ok_or_else(|| invalid("Steam root unavailable for rollback"))?
                .canonicalize()?;
            let userdata = root.join("userdata");
            let tail = target
                .strip_prefix(&userdata)
                .map_err(|_| invalid("Steam configuration path outside userdata"))?;
            let mut parts = tail.components();
            if !matches!(parts.next(), Some(Component::Normal(_)))
                || parts.as_path() != Path::new("config/localconfig.vdf")
            {
                return Err(invalid("not a known Steam configuration path"));
            }
            scoped(&root, target)?;
            if !fs::symlink_metadata(target)?.is_file() {
                return Err(invalid("Steam configuration is not a regular file"));
            }
            let running = crate::steamconfig::running_steam_processes(self.proc_root)?;
            if !running.is_empty() {
                return Err(invalid(format!("a Steam client is running (pid {running:?}); exit Steam completely before rollback")));
            }
        } else {
            if !segment(Path::new(&self.game_key)) || !segment(Path::new(&self.route)) {
                return Err(invalid("invalid profile identity"));
            }
            let expected = self
                .state
                .join("profiles")
                .join(&self.game_key)
                .join(format!("{}.json", self.route));
            if target != &expected {
                return Err(invalid("not the transaction's route profile"));
            }
            scoped(self.state, target)?;
            match target.symlink_metadata() {
                Ok(meta) if meta.is_file() => (),
                Ok(_) => return Err(invalid("route profile is not a regular file")),
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

fn undo(
    op: &Operation,
    operations: &[Operation],
    guard: &GameLock,
    journal: &Path,
    external: &External<'_>,
) -> io::Result<String> {
    let target = &op.path;
    let name = target.display();
    if op.external || op.steam_config {
        external.check(op)?;
    }
    if op.kind == "note" {
        return Ok(format!(
            "skip note {}",
            op.note.as_deref().unwrap_or("None")
        ));
    }
    let root = guard.game_dir();
    if !op.external {
        scoped(root, target)?;
    }
    if op.kind == "mkdir" {
        let stop = op.note.as_deref().map(Path::new).unwrap_or(root);
        if !stop.starts_with(root)
            || !target.starts_with(stop)
            || stop == target
            || stop.components().any(|c| c == Component::ParentDir)
        {
            return Err(invalid("invalid directory rollback ancestor"));
        }
        let mut removed = Vec::new();
        for dir in target.ancestors().take_while(|dir| *dir != stop) {
            match fs::remove_dir(dir) {
                Ok(()) => {
                    File::open(dir.parent().expect("scoped directory"))?.sync_all()?;
                    removed.push(dir.display().to_string());
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => break,
                Err(e) => return Err(e),
            }
        }
        return Ok(if removed.is_empty() {
            format!("kept {name} (not empty)")
        } else {
            format!("rmdir {}", removed.join(" , "))
        });
    }
    if !matches!(
        op.kind.as_str(),
        "created" | "absent" | "replaced" | "deleted" | "adopted" | "symlink"
    ) {
        return Err(invalid("unknown operation kind"));
    }
    let image = preimage(op, journal)?;
    match (op.kind.as_str(), image.is_some()) {
        ("created" | "absent", true) => {
            return Err(invalid("creation record unexpectedly has a pre-image"))
        }
        ("replaced" | "deleted" | "adopted", false) => {
            return Err(invalid("required pre-image not recorded"))
        }
        _ => (),
    }
    if op.external && matches!(image, Some(PreImage::Link(_))) {
        return Err(invalid("external symlink pre-image refused"));
    }
    let current = fingerprint(target)?;
    if op.external && op.post_image.is_none() {
        let expected = image
            .as_ref()
            .map_or_else(|| "absent".into(), PreImage::fingerprint);
        if (image.is_some() && op.sha256.is_none()) || current != expected {
            return Err(invalid(
                "unsealed configuration may have changed; inspect and restore manually",
            ));
        }
        return Ok(format!("already at pre-image {name}"));
    }
    if let Some(post) = op.post_image.as_deref() {
        if post == "pending" {
            let expected = image
                .as_ref()
                .map_or_else(|| "absent".into(), PreImage::fingerprint);
            if current != expected {
                return Err(invalid(
                    "unsealed game operation may have changed; inspect and restore manually",
                ));
            }
            return Ok(format!("already at pre-image {name}"));
        }
        if current != post {
            return Err(invalid("game file changed since this transaction"));
        }
    }
    let parent = target.parent().expect("scoped path");
    let recheck = || -> io::Result<()> {
        if op.external {
            external.check(op)?;
        } else {
            scoped(root, target)?;
        }
        if fingerprint(target)? != current {
            return Err(invalid("file changed during rollback"));
        }
        Ok(())
    };
    match op.kind.as_str() {
        "created" | "absent" => {
            if op.kind == "absent"
                && operations
                    .iter()
                    .any(|item| item.kind == "adopted" && item.path == *target)
            {
                return Ok(format!("kept {name} (a pre-image exists for it)"));
            }
            if current == "absent" {
                return Ok(format!("already absent {name}"));
            }
            recheck()?;
            fs::remove_file(target)?;
            File::open(parent)?.sync_all()?;
            Ok(if op.kind == "absent" {
                format!("deleted {name} (did not exist before)")
            } else {
                format!("deleted {name}")
            })
        }
        _ => match image {
            None => Ok(format!("no pre-image for {name}")),
            Some(PreImage::File(path, digest)) => {
                fs::create_dir_all(parent)?;
                let mut staged = tempfile::NamedTempFile::new_in(parent)?;
                io::copy(&mut File::open(path)?, &mut staged)?;
                if hash_file(staged.path())?.1 != digest {
                    return Err(invalid("pre-image changed during restore"));
                }
                if let Some(mode) = op.mode.filter(|mode| *mode != 0) {
                    staged
                        .as_file()
                        .set_permissions(fs::Permissions::from_mode(mode & 0o7777))?;
                }
                staged.as_file().sync_all()?;
                recheck()?;
                if current == "absent" {
                    staged.persist_noclobber(target)?;
                } else {
                    staged.persist(target)?;
                }
                File::open(parent)?.sync_all()?;
                Ok(format!("restored {name}"))
            }
            Some(PreImage::Link(link)) => {
                fs::create_dir_all(parent)?;
                if current == "absent" {
                    recheck()?;
                    symlink(link, target)?;
                } else {
                    let staged = tempfile::tempdir_in(parent)?;
                    symlink(link, staged.path().join("link"))?;
                    recheck()?;
                    fs::rename(staged.path().join("link"), target)?;
                }
                File::open(parent)?.sync_all()?;
                Ok(format!("restored symlink {name}"))
            }
        },
    }
}
