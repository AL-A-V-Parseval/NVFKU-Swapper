//! Version-1 write-ahead journal for game-local operations.
use crate::{providers::hash_file, transaction::GameLock};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Serialize)]
struct Operation {
    kind: &'static str,
    path: PathBuf,
    backup: Option<PathBuf>,
    sha256: Option<String>,
    size: Option<u64>,
    mode: Option<u32>,
    source: Option<String>,
    note: Option<PathBuf>,
    at: f64,
    rollback_done: bool,
    external: bool,
    steam_config: bool,
    pre_image: Option<String>,
    post_image: Option<String>,
}

#[derive(Serialize)]
struct Manifest<'a> {
    version: u32,
    id: String,
    game_key: String,
    game_dir: &'a Path,
    route: String,
    created_at: f64,
    finished: bool,
    rolled_back: bool,
    rollback_started: bool,
    tool: serde_json::Value,
    operations: Vec<Operation>,
}

fn now() -> io::Result<f64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs_f64())
}

fn regular_dir(path: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(path)?.is_dir() {
        return Err(io::Error::other("expected a real journal directory"));
    }
    Ok(())
}

pub struct Writer<'a> {
    guard: &'a GameLock,
    dir: PathBuf,
    manifest: Manifest<'a>,
    failed: bool,
}

impl<'a> Writer<'a> {
    pub fn begin(guard: &'a mut GameLock, route: &str) -> io::Result<Self> {
        let game_dir = guard.game_dir();
        let name = game_dir
            .to_str()
            .ok_or_else(|| io::Error::other("game root is not UTF-8"))?;
        let game_key = format!("{:x}", Sha256::digest(name.as_bytes()))[..16].to_owned();
        Self::begin_for_game(guard, route, &game_key)
    }

    pub fn begin_for_game(
        guard: &'a mut GameLock,
        route: &str,
        game_key: &str,
    ) -> io::Result<Self> {
        let game_key = crate::providers::one_component(game_key)?.to_owned();
        if game_key == ".locks" {
            return Err(io::Error::other("reserved journal game key"));
        }
        let route = crate::providers::one_component(route)?;
        let game_dir = guard.game_dir();
        let parent = guard.backups().join(&game_key);
        let created_at = now()?;
        match fs::create_dir(&parent) {
            Ok(()) => File::open(guard.backups())?.sync_all()?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
        regular_dir(&parent)?;
        let dir = tempfile::Builder::new()
            .prefix(&format!("{}-", created_at as u64))
            .tempdir_in(&parent)?
            .keep();
        let id = dir
            .file_name()
            .and_then(|name| name.to_str())
            .expect("generated ASCII journal ID")
            .to_owned();
        File::open(parent)?.sync_all()?;
        let writer = Self {
            guard,
            dir,
            failed: false,
            manifest: Manifest {
                version: 1,
                id,
                game_key,
                game_dir,
                route: route.into(),
                created_at,
                finished: false,
                rolled_back: false,
                rollback_started: false,
                tool: serde_json::json!({"name":"nvfku","journal_version":1}),
                operations: Vec::new(),
            },
        };
        writer.flush()?;
        Ok(writer)
    }

    pub fn id(&self) -> &str {
        &self.manifest.id
    }

    fn flush(&self) -> io::Result<()> {
        regular_dir(&self.dir)?;
        let mut output = tempfile::NamedTempFile::new_in(&self.dir)?;
        serde_json::to_writer_pretty(&mut output, &self.manifest)?;
        output.as_file().sync_all()?;
        output.persist(self.dir.join("manifest.json"))?;
        File::open(&self.dir)?.sync_all()
    }

    fn operation(kind: &'static str, target: &Path) -> io::Result<Operation> {
        Ok(Operation {
            kind,
            path: target.into(),
            backup: None,
            sha256: None,
            size: None,
            mode: None,
            source: None,
            note: None,
            at: now()?,
            rollback_done: false,
            external: false,
            steam_config: false,
            pre_image: None,
            post_image: None,
        })
    }

    fn ensure_parent(&mut self, target: &Path) -> io::Result<()> {
        let parent = target.parent().expect("validated game destination");
        let mut current = self.guard.game_dir().to_owned();
        for part in parent
            .strip_prefix(&current)
            .expect("validated game parent")
            .components()
        {
            let Component::Normal(name) = part else {
                return Err(io::Error::other("invalid game parent"));
            };
            let next = current.join(name);
            match fs::symlink_metadata(&next) {
                Ok(meta) if meta.is_dir() => (),
                Ok(_) => return Err(io::Error::other("unsafe game parent")),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    let mut op = Self::operation("mkdir", &next)?;
                    op.note = Some(current.clone());
                    self.manifest.operations.push(op);
                    self.flush()?;
                    fs::create_dir(&next)?;
                    File::open(&current)?.sync_all()?;
                }
                Err(e) => return Err(e),
            }
            current = next;
        }
        Ok(())
    }

    fn take_preimage(&self, op: &mut Operation, meta: &fs::Metadata) -> io::Result<()> {
        let files = self.dir.join("files");
        match fs::create_dir(&files) {
            Ok(()) => File::open(&self.dir)?.sync_all()?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
        regular_dir(&files)?;
        let mut backup = tempfile::NamedTempFile::new_in(&files)?;
        let mut link = None;
        if meta.is_symlink() {
            let value = fs::read_link(&op.path)?
                .into_os_string()
                .into_string()
                .map_err(|_| io::Error::other("symlink target is not UTF-8"))?;
            backup.write_all(value.as_bytes())?;
            op.pre_image = Some(format!("symlink:{value}"));
            link = Some(value);
        } else if meta.is_file() {
            io::copy(&mut File::open(&op.path)?, &mut backup)?;
            let (size, digest) = hash_file(backup.path())?;
            if size != meta.len() || hash_file(&op.path)? != (size, digest.clone()) {
                return Err(io::Error::other("game file changed during backup"));
            }
            op.size = Some(size);
            op.mode = Some(meta.mode());
            op.pre_image = Some(format!("sha256:{digest}"));
            op.sha256 = Some(digest);
        } else {
            return Err(io::Error::other("unsupported game file type"));
        }
        backup.as_file().sync_all()?;
        let (_, path) = backup.keep()?;
        if let Some(value) = link {
            let mut marker = path.as_os_str().to_owned();
            marker.push(".symlink");
            let mut file = File::create_new(PathBuf::from(marker))?;
            file.write_all(value.as_bytes())?;
            file.sync_all()?;
        }
        File::open(files)?.sync_all()?;
        op.backup = Some(
            path.strip_prefix(&self.dir)
                .expect("backup inside journal")
                .to_owned(),
        );
        Ok(())
    }

    pub fn replace(
        &mut self,
        target: &Path,
        input: impl Read,
        source: &str,
        executable: bool,
    ) -> io::Result<()> {
        self.change(target, Some(input), source, executable, None)
    }

    pub fn create_file(&mut self, target: &Path, input: impl Read, source: &str) -> io::Result<()> {
        self.change(target, Some(input), source, false, Some("absent"))
    }

    pub fn replace_if_unchanged(
        &mut self,
        target: &Path,
        input: impl Read,
        source: &str,
        expected: &str,
    ) -> io::Result<()> {
        self.change(target, Some(input), source, false, Some(expected))
    }

    pub fn created_at(&self) -> f64 {
        self.manifest.created_at
    }

    pub fn preflight_files(&self, sources: &[&Path], destinations: &[&Path]) -> io::Result<()> {
        self.guard.preflight_files(sources, destinations)
    }

    pub fn remove(&mut self, target: &Path, source: &str) -> io::Result<()> {
        self.change(target, None::<io::Empty>, source, false, None)
    }

    fn change(
        &mut self,
        target: &Path,
        mut input: Option<impl Read>,
        source: &str,
        executable: bool,
        required_preimage: Option<&str>,
    ) -> io::Result<()> {
        if self.failed {
            return Err(io::Error::other("journal requires recovery"));
        }
        self.failed = true;
        self.guard.preflight_files(&[], &[target])?;
        if input.is_some() {
            self.ensure_parent(target)?;
        }
        let metadata = match fs::symlink_metadata(target) {
            Ok(meta) => Some(meta),
            Err(e) if e.kind() == io::ErrorKind::NotFound && input.is_some() => None,
            Err(e) => return Err(e),
        };
        if required_preimage == Some("absent") && metadata.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "destination already exists",
            ));
        }
        let mut op = Self::operation(
            if input.is_none() {
                "deleted"
            } else if metadata.is_some() {
                "replaced"
            } else {
                "created"
            },
            target,
        )?;
        op.source = Some(source.into());
        if let Some(meta) = &metadata {
            self.take_preimage(&mut op, meta)?;
        }
        let parent = target.parent().expect("validated game destination");
        let mut staged = None;
        let mut post = "absent".to_owned();
        if let Some(input) = input.as_mut() {
            let mut content = tempfile::NamedTempFile::new_in(parent)?;
            io::copy(input, &mut content)?;
            if executable {
                content
                    .as_file()
                    .set_permissions(fs::Permissions::from_mode(0o755))?;
            }
            content.as_file().sync_all()?;
            post = format!("sha256:{}", hash_file(content.path())?.1);
            staged = Some(content);
        }
        self.guard.preflight_files(&[], &[target])?;
        let expected = op.pre_image.as_deref().unwrap_or("absent");
        if required_preimage.is_some_and(|required| required != expected) {
            return Err(io::Error::other("destination changed since preflight"));
        }
        if fingerprint(target)? != expected {
            return Err(io::Error::other("game file changed before publication"));
        }
        op.post_image = Some("pending".into());
        self.manifest.operations.push(op);
        self.flush()?;
        match staged {
            Some(content) if metadata.is_none() => {
                content.persist_noclobber(target)?;
            }
            Some(content) => {
                content.persist(target)?;
            }
            None => fs::remove_file(target)?,
        }
        File::open(parent)?.sync_all()?;
        self.manifest
            .operations
            .last_mut()
            .expect("recorded operation")
            .post_image = Some(post);
        self.flush()?;
        self.failed = false;
        Ok(())
    }

    /// Update this transaction's own route profile, never an arbitrary external path.
    pub fn write_profile(
        &mut self,
        mut payload: serde_json::Map<String, serde_json::Value>,
    ) -> io::Result<PathBuf> {
        if self.failed {
            return Err(io::Error::other("journal requires recovery"));
        }
        self.failed = true;
        let root = self.guard.state();
        let target = root
            .join("profiles")
            .join(&self.manifest.game_key)
            .join(format!("{}.json", self.manifest.route));
        super::rollback::scoped(root, &target)?;
        let parent = target.parent().expect("profile has parent");
        fs::create_dir_all(parent)?;
        super::rollback::scoped(root, &target)?;
        let metadata = match target.symlink_metadata() {
            Ok(meta) if meta.is_file() => Some(meta),
            Ok(_) => return Err(io::Error::other("unsafe route profile")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let mut op = Self::operation(
            if metadata.is_some() {
                "replaced"
            } else {
                "created"
            },
            &target,
        )?;
        op.external = true;
        op.source = Some("route profile".into());
        if let Some(meta) = &metadata {
            self.take_preimage(&mut op, meta)?;
        }
        payload.insert("version".into(), 1.into());
        let mut staged = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer_pretty(&mut staged, &payload)?;
        staged.as_file().sync_all()?;
        let post = format!("sha256:{}", hash_file(staged.path())?.1);
        let before = op.pre_image.clone().unwrap_or_else(|| "absent".into());
        self.manifest.operations.push(op);
        self.flush()?;
        super::rollback::scoped(root, &target)?;
        if fingerprint(&target)? != before {
            return Err(io::Error::other("route profile changed before publication"));
        }
        if metadata.is_some() {
            staged.persist(&target)?;
        } else {
            staged.persist_noclobber(&target)?;
        }
        File::open(parent)?.sync_all()?;
        self.manifest
            .operations
            .last_mut()
            .expect("recorded operation")
            .post_image = Some(post);
        self.flush()?;
        self.failed = false;
        Ok(target)
    }

    /// Set launch options for this transaction's Steam game. Refuse a stale
    /// approval and recheck Steam immediately before publishing the edit.
    pub fn write_steam_launch_options(
        &mut self,
        steam_root: &Path,
        expected: Option<&str>,
        value: &str,
    ) -> io::Result<bool> {
        self.write_steam_launch_options_from(steam_root, Path::new("/proc"), expected, value, None)
    }

    pub(crate) fn write_approved_steam_launch_options(
        &mut self,
        steam_root: &Path,
        approved_config: &Path,
        expected: Option<&str>,
        value: &str,
    ) -> io::Result<bool> {
        self.write_steam_launch_options_from(
            steam_root,
            Path::new("/proc"),
            expected,
            value,
            Some(approved_config),
        )
    }

    pub(super) fn write_steam_launch_options_from(
        &mut self,
        steam_root: &Path,
        proc_root: &Path,
        expected: Option<&str>,
        value: &str,
        approved_config: Option<&Path>,
    ) -> io::Result<bool> {
        use crate::steamconfig;
        if self.failed {
            return Err(io::Error::other("journal requires recovery"));
        }
        self.failed = true;
        let appid = self
            .manifest
            .game_key
            .strip_prefix("steam-")
            .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
            .ok_or_else(|| io::Error::other("launch options require a Steam game key"))?;
        let root = steam_root.canonicalize()?;
        let require_stopped = || -> io::Result<()> {
            let running = steamconfig::running_steam_processes(proc_root)?;
            if !running.is_empty() {
                return Err(io::Error::other(format!("a Steam client is running (pid {running:?}); exit Steam completely before updating launch options")));
            }
            Ok(())
        };
        require_stopped()?;
        let target = steamconfig::config_file(&root)?;
        if approved_config.is_some_and(|approved| approved != target) {
            return Err(io::Error::other("Steam account changed since approval"));
        }
        super::rollback::scoped(&root, &target)?;
        let meta = target.symlink_metadata()?;
        if !meta.is_file() {
            return Err(io::Error::other(
                "Steam configuration is not a regular file",
            ));
        }
        let text = fs::read_to_string(&target)?;
        let current = steamconfig::read_launch_options(&text, appid).map_err(io::Error::other)?;
        if current.as_deref() != expected {
            return Err(io::Error::other(
                "Steam launch options changed since approval",
            ));
        }
        if current.as_deref() == Some(value) {
            self.failed = false;
            return Ok(false);
        }
        let edited = steamconfig::edit_launch_options(&text, appid, Some(value))
            .map_err(io::Error::other)?;
        let before = format!("sha256:{:x}", Sha256::digest(text.as_bytes()));
        let mut op = Self::operation("replaced", &target)?;
        op.external = true;
        op.steam_config = true;
        op.source = Some("Steam launch options".into());
        self.take_preimage(&mut op, &meta)?;
        if op.pre_image.as_deref() != Some(&before) {
            return Err(io::Error::other(
                "Steam configuration changed during snapshot",
            ));
        }
        let parent = target.parent().expect("Steam configuration has parent");
        let mut staged = tempfile::NamedTempFile::new_in(parent)?;
        staged.write_all(edited.as_bytes())?;
        staged
            .as_file()
            .set_permissions(fs::Permissions::from_mode(meta.mode() & 0o777))?;
        staged.as_file().sync_all()?;
        let post = format!("sha256:{}", hash_file(staged.path())?.1);
        self.manifest.operations.push(op);
        self.flush()?;
        super::rollback::scoped(&root, &target)?;
        if steamconfig::config_file(&root)? != target || fingerprint(&target)? != before {
            return Err(io::Error::other(
                "Steam configuration changed before publication",
            ));
        }
        require_stopped()?;
        staged.persist(&target)?;
        File::open(parent)?.sync_all()?;
        self.manifest
            .operations
            .last_mut()
            .expect("recorded operation")
            .post_image = Some(post);
        self.flush()?;
        self.failed = false;
        Ok(true)
    }

    /// Compensate while still holding the same game lock as the failed install.
    pub fn rollback(self, steam_root: Option<&Path>) -> io::Result<super::Report> {
        super::rollback::rollback_locked(
            &self.dir,
            &self.manifest.id,
            self.guard,
            steam_root,
            Path::new("/proc"),
        )
    }

    /// Flush install completion without consuming the writer on failure.
    fn seal(&mut self) -> io::Result<PathBuf> {
        if self.failed {
            return Err(io::Error::other("cannot finish a failed journal"));
        }
        self.manifest.finished = true;
        self.flush()?;
        crate::steam::scan_cache::invalidate(self.guard.state());
        Ok(self.dir.join("manifest.json"))
    }

    pub fn finish(mut self) -> io::Result<PathBuf> {
        self.seal()
    }
}

#[derive(Debug)]
pub enum InstallError {
    Begin(io::Error),
    Failed {
        journal_id: String,
        cause: io::Error,
        recovery: Result<super::Report, io::Error>,
    },
}

impl std::fmt::Display for InstallError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Begin(error) => error.fmt(out),
            Self::Failed {
                journal_id,
                cause,
                recovery,
            } => {
                write!(out, "install failed: {cause}")?;
                match recovery {
                    Ok(report) if report.ok => write!(out, "; changes rolled back ({journal_id})"),
                    Ok(report) => write!(
                        out,
                        "; rollback incomplete; run nvfku rollback {journal_id}: {}",
                        report.failed.join("; ")
                    ),
                    Err(error) => write!(
                        out,
                        "; rollback failed; run nvfku rollback {journal_id}: {error}"
                    ),
                }
            }
        }
    }
}

impl std::error::Error for InstallError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(match self {
            Self::Begin(error) | Self::Failed { cause: error, .. } => error,
        })
    }
}

/// Execute a route with one game lock from preflight through completion or compensation.
pub fn install<T>(
    state: &Path,
    game_dir: &Path,
    game_key: &str,
    route: &str,
    steam_root: Option<&Path>,
    apply: impl FnOnce(&mut Writer<'_>) -> io::Result<T>,
) -> Result<(T, String), InstallError> {
    let mut lock = GameLock::for_install(state, game_dir).map_err(InstallError::Begin)?;
    let mut writer =
        Writer::begin_for_game(&mut lock, route, game_key).map_err(InstallError::Begin)?;
    let journal_id = writer.id().to_owned();
    match apply(&mut writer).and_then(|value| writer.seal().map(|_| value)) {
        Ok(value) => Ok((value, journal_id)),
        Err(cause) => Err(InstallError::Failed {
            journal_id,
            cause,
            recovery: writer.rollback(steam_root),
        }),
    }
}

pub(super) fn fingerprint(path: &Path) -> io::Result<String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_symlink() => Ok(format!(
            "symlink:{}",
            fs::read_link(path)?
                .to_str()
                .ok_or_else(|| io::Error::other("symlink target is not UTF-8"))?
        )),
        Ok(meta) if meta.is_file() => Ok(format!("sha256:{}", hash_file(path)?.1)),
        Ok(_) => Err(io::Error::other("unsupported game path type")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok("absent".into()),
        Err(e) => Err(e),
    }
}
