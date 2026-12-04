//! Cooperative install/rollback exclusion using the legacy engine's lock key.
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
};

/// Keep this guard alive through installation or rollback. Compensation should
/// reuse the original guard rather than reacquiring the lock. Lock files are
/// intentionally left in place; unlinking one would split lock ownership.
#[derive(Debug)]
pub struct GameLock {
    root: PathBuf,
    state: PathBuf,
    backups: PathBuf,
    _file: File,
}

impl Drop for GameLock {
    fn drop(&mut self) {
        // Unlock the open file description explicitly. A concurrent fork can
        // briefly retain a reference even though the descriptor is close-on-exec.
        let _ = fs2::FileExt::unlock(&self._file);
    }
}

impl GameLock {
    pub fn acquire(state: &Path, game_dir: &Path) -> io::Result<Self> {
        let root = game_dir.canonicalize()?;
        if !root.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "game root is not a directory",
            ));
        }
        let name = root
            .to_str()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "game root is not UTF-8"))?;
        let key = format!("{:x}", Sha256::digest(name.as_bytes()));
        let backups = state.join("backups");
        fs::create_dir_all(&backups)?;
        let backups = backups.canonicalize()?;
        let locks = backups.join(".locks");
        fs::create_dir_all(&locks)?;
        let file = OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .open(locks.join(format!("{key}.lock")))?;
        fs2::FileExt::try_lock_exclusive(&file).map_err(|error| {
            if error.kind() == fs2::lock_contended_error().kind() {
                io::Error::new(error.kind(), format!("Another install or rollback is active for {}. Wait for it to finish and retry.", root.display()))
            } else { error }
        })?;
        Ok(Self {
            root,
            state: state.canonicalize()?,
            backups,
            _file: file,
        })
    }

    pub fn for_install(state: &Path, game_dir: &Path) -> io::Result<Self> {
        let guard = Self::acquire(state, game_dir)?;
        crate::journal::require_no_pending(state, guard.game_dir())?;
        Ok(guard)
    }

    /// Validate file inputs before a route writes anything. Destinations may
    /// have missing parents, but may not traverse symlinks or non-directories.
    /// A leaf symlink can only be replaced as a directory entry, never followed.
    pub fn preflight_files(&self, sources: &[&Path], destinations: &[&Path]) -> io::Result<()> {
        for source in sources {
            if !fs::metadata(source)?.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("required source is not a file: {}", source.display()),
                ));
            }
        }
        for target in destinations {
            let reject = || {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unsafe game destination: {}", target.display()),
                )
            };
            let relative = target.strip_prefix(&self.root).map_err(|_| reject())?;
            let mut parts = relative.components().peekable();
            if parts.peek().is_none() {
                return Err(reject());
            }
            let mut path = self.root.clone();
            while let Some(part) = parts.next() {
                let std::path::Component::Normal(name) = part else {
                    return Err(reject());
                };
                path.push(name);
                match fs::symlink_metadata(&path) {
                    Ok(meta)
                        if if parts.peek().is_some() {
                            meta.is_dir()
                        } else {
                            meta.is_file() || meta.is_symlink()
                        } => {}
                    Ok(_) => return Err(reject()),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(())
    }

    pub(crate) fn state(&self) -> &Path {
        &self.state
    }

    pub(crate) fn backups(&self) -> &Path {
        &self.backups
    }

    pub fn game_dir(&self) -> &Path {
        &self.root
    }
}
