//! Import legacy state without replacing existing user data.
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

const MARKER: &str = ".migrated-from-dlss5ctl";

pub fn migrate_legacy(home: &Path, state: &Path) -> io::Result<()> {
    let legacy = home.join(".local/share/dlss5ctl");
    if !legacy.is_dir() || state.join(MARKER).exists() {
        return Ok(());
    }
    fs::create_dir_all(state)?;
    if legacy.canonicalize()? == state.canonicalize()? {
        return Ok(());
    }
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(state.join(".legacy-migration.lock"))?;
    fs2::FileExt::lock_exclusive(&lock)?;
    if state.join(MARKER).exists() {
        return Ok(());
    }
    // A caller-selected nested root would cause recursion into its own outputs.
    if state.canonicalize()?.starts_with(legacy.canonicalize()?) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "state root is inside the legacy state",
        ));
    }
    let copied = merge(&legacy, state)?;
    let mut marker = tempfile::NamedTempFile::new_in(state)?;
    writeln!(marker, "merged {copied} file(s) from {}", legacy.display())?;
    marker.as_file().sync_all()?;
    match marker.persist_noclobber(state.join(MARKER)) {
        Ok(_) => Ok(()),
        Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(err) => Err(err.error),
    }
}

fn merge(source: &Path, target: &Path) -> io::Result<usize> {
    let mut copied = 0;
    for item in fs::read_dir(source)? {
        let item = item?;
        let kind = item.file_type()?;
        let destination = target.join(item.file_name());
        let existing = match destination.symlink_metadata() {
            Ok(meta) => Some(meta),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(err) => return Err(err),
        };
        if kind.is_dir() {
            if let Some(existing) = existing {
                if !existing.is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!(
                            "legacy state directory conflicts with {}",
                            destination.display()
                        ),
                    ));
                }
            } else {
                fs::create_dir(&destination)?;
            }
            copied += merge(&item.path(), &destination)?;
        } else if kind.is_file() && existing.is_none() {
            let mut input = File::open(item.path())?;
            let mut partial = tempfile::NamedTempFile::new_in(target)?;
            io::copy(&mut input, &mut partial)?;
            partial
                .as_file()
                .set_permissions(input.metadata()?.permissions())?;
            partial.as_file().sync_all()?;
            match partial.persist_noclobber(destination) {
                Ok(_) => copied += 1,
                Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => (),
                Err(err) => return Err(err.error),
            }
        } else if !kind.is_dir() && !kind.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "legacy state contains a non-regular entry: {}",
                    item.path().display()
                ),
            ));
        }
    }
    Ok(copied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retains_original_backup_and_does_not_replace_active_settings() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let legacy = home.join(".local/share/dlss5ctl");
        let state = home.join(".local/share/nvfku");
        let backup = "backups/42/originals/game.dll";
        fs::create_dir_all(legacy.join("backups/42/originals")).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::write(legacy.join(backup), b"legacy bytes").unwrap();
        fs::write(legacy.join("settings.json"), b"old settings").unwrap();
        fs::write(state.join("settings.json"), b"new settings").unwrap();
        migrate_legacy(home, &state).unwrap();
        assert_eq!(fs::read(state.join(backup)).unwrap(), b"legacy bytes");
        assert_eq!(fs::read(legacy.join(backup)).unwrap(), b"legacy bytes");
        assert_eq!(
            fs::read(state.join("settings.json")).unwrap(),
            b"new settings"
        );
        fs::write(legacy.join("later"), b"not imported").unwrap();
        migrate_legacy(home, &state).unwrap();
        assert!(!state.join("later").exists());
    }

    #[test]
    fn does_not_write_through_destination_directory_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let legacy = home.join(".local/share/dlss5ctl");
        let state = home.join("active");
        let outside = home.join("outside");
        fs::create_dir_all(legacy.join("backups")).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(legacy.join("backups/original.dll"), b"original").unwrap();
        std::os::unix::fs::symlink(&outside, state.join("backups")).unwrap();
        assert!(migrate_legacy(home, &state).is_err());
        assert!(!state.join(MARKER).exists());
        assert!(!outside.join("original.dll").exists());
    }
}
