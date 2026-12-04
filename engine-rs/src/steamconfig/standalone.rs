use super::{config_file, edit_launch_options, read_launch_options, running_steam_processes};
use serde::Serialize;
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

#[derive(Debug, Serialize)]
pub struct WriteResult {
    pub config: PathBuf,
    pub value: String,
    pub previous: Option<String>,
    pub backup: Option<PathBuf>,
    pub created_key: bool,
    pub verified: bool,
    pub notes: Vec<String>,
}

pub(super) fn target(root: Option<&Path>, explicit: Option<&Path>) -> io::Result<PathBuf> {
    let path = if let Some(explicit) = explicit {
        let name = explicit
            .file_name()
            .filter(|name| *name == "localconfig.vdf")
            .ok_or_else(|| io::Error::other("--config must identify a localconfig.vdf file"))?;
        let parent = explicit
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        parent.canonicalize()?.join(name)
    } else {
        let root = root
            .ok_or_else(|| io::Error::other("Steam root not found"))?
            .canonicalize()?;
        let path = config_file(&root)?;
        if path.parent().expect("config parent").canonicalize()? != path.parent().unwrap() {
            return Err(io::Error::other("Steam configuration has a symlink parent"));
        }
        path
    };
    if !path.symlink_metadata()?.is_file() {
        return Err(io::Error::other(
            "Steam configuration is not a regular file",
        ));
    }
    Ok(path)
}

pub(super) fn read_text(path: &Path) -> io::Result<String> {
    const LIMIT: u64 = 64 * 1024 * 1024;
    let mut raw = String::new();
    File::open(path)?.take(LIMIT + 1).read_to_string(&mut raw)?;
    if raw.len() as u64 > LIMIT {
        return Err(io::Error::other("Steam configuration exceeds size limit"));
    }
    Ok(raw)
}

pub fn inspect_options(
    root: Option<&Path>,
    explicit: Option<&Path>,
    appid: &str,
) -> io::Result<super::SteamState> {
    let config = target(root, explicit)?;
    let current = read_launch_options(&read_text(&config)?, appid).map_err(io::Error::other)?;
    Ok(super::SteamState {
        running_pids: running_steam_processes(Path::new("/proc"))?,
        config: Some(config),
        current,
        config_error: None,
    })
}

pub fn write_options(
    state: &Path,
    root: Option<&Path>,
    explicit: Option<&Path>,
    appid: &str,
    value: Option<&str>,
    dry_run: bool,
) -> io::Result<WriteResult> {
    write_from(
        state,
        root,
        explicit,
        appid,
        value,
        dry_run,
        Path::new("/proc"),
    )
}

fn write_from(
    state: &Path,
    root: Option<&Path>,
    explicit: Option<&Path>,
    appid: &str,
    value: Option<&str>,
    dry_run: bool,
    proc_root: &Path,
) -> io::Result<WriteResult> {
    let require_stopped = || {
        let pids = running_steam_processes(proc_root)?;
        if !pids.is_empty() {
            return Err(io::Error::other(format!(
                "Steam is running (pid {pids:?}); exit Steam completely first"
            )));
        }
        Ok(())
    };
    require_stopped()?;
    let config = target(root, explicit)?;
    let parent = config.parent().expect("config parent");
    // Keep dry runs read-only; real writes serialize across games sharing this config.
    let _lock = if dry_run {
        None
    } else {
        Some(crate::transaction::GameLock::acquire(state, parent)?)
    };
    let original = read_text(&config)?;
    let previous = read_launch_options(&original, appid).map_err(io::Error::other)?;
    if value.is_none() && previous.is_none() {
        return Err(io::Error::other(format!(
            "appid {appid} has no LaunchOptions to remove"
        )));
    }
    let edited = edit_launch_options(&original, appid, value).map_err(io::Error::other)?;
    let mut result = WriteResult {
        config: config.clone(),
        value: value.unwrap_or("(removed)").to_owned(),
        created_key: previous.is_none(),
        previous,
        backup: None,
        verified: false,
        notes: vec![],
    };
    if edited == original {
        result.verified = true;
        result.notes.push("already set; nothing to write".into());
        return Ok(result);
    }
    if dry_run {
        result.notes.push("dry run: nothing was written".into());
        return Ok(result);
    }
    let mode = config.symlink_metadata()?.permissions().mode() & 0o777;
    let backup_dir = state.canonicalize()?.join("steam-config-backups");
    match fs::create_dir(&backup_dir) {
        Ok(()) => (),
        Err(e)
            if e.kind() == io::ErrorKind::AlreadyExists
                && backup_dir.symlink_metadata()?.is_dir() => {}
        Err(e) => return Err(e),
    }
    let mut backup = tempfile::Builder::new()
        .prefix("localconfig.vdf.")
        .suffix(".bak")
        .tempfile_in(&backup_dir)?;
    backup.write_all(original.as_bytes())?;
    backup.as_file().sync_all()?;
    if read_text(backup.path())? != original {
        return Err(io::Error::other(
            "Steam configuration backup did not verify",
        ));
    }
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    staged.write_all(edited.as_bytes())?;
    staged
        .as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    staged.as_file().sync_all()?;
    let unchanged = || -> io::Result<()> {
        if target(root, explicit)? != config
            || read_text(&config)? != original
            || config.symlink_metadata()?.permissions().mode() & 0o777 != mode
        {
            return Err(io::Error::other(
                "Steam configuration changed before publication",
            ));
        }
        require_stopped()
    };
    unchanged()?;
    let (_, backup) = backup.keep().map_err(|e| e.error)?;
    let publish = || -> io::Result<()> {
        File::open(&backup_dir)?.sync_all()?;
        File::open(backup_dir.parent().expect("backup directory parent"))?.sync_all()?;
        unchanged()?;
        staged.persist(&config).map_err(|e| e.error)?;
        File::open(parent)?.sync_all()?;
        // A differing readback is treated as an external change. Never undo
        // that change blindly; the verified original remains in the backup.
        if read_text(&config)? != edited {
            return Err(io::Error::other(
                "Steam configuration changed after publication",
            ));
        }
        Ok(())
    };
    publish()
        .map_err(|e| io::Error::other(format!("{e}; verified backup: {}", backup.display())))?;
    result.backup = Some(backup);
    result.verified = true;
    result
        .notes
        .push("Start Steam again for the change to be adopted.".into());
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guarded_writes_keep_exact_backup_and_preserve_other_games() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("state");
        let steam = tmp.path().join("steam");
        let proc = tmp.path().join("proc");
        let config = steam.join("userdata/1/config/localconfig.vdf");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::create_dir_all(proc.join("42")).unwrap();
        let pid = proc.join("42/cmdline");
        fs::write(&pid, b"/fixture/ubuntu12_32/steam\0").unwrap();
        let original = "\u{feff}UserLocalConfigStore { Software { Valve { Steam { apps { 42 { LaunchOptions \"old\" } 43 { LaunchOptions \"keep\" } } } } } }\r\n";
        fs::write(&config, original).unwrap();
        let update =
            |value, dry_run| write_from(&state, Some(&steam), None, "42", value, dry_run, &proc);
        assert!(update(Some("new"), false)
            .unwrap_err()
            .to_string()
            .contains("Steam is running"));
        assert!(!state.exists());
        fs::write(&pid, b"/bin/unrelated\0").unwrap();
        let preview = update(Some("new"), true).unwrap();
        assert!(!preview.verified && preview.backup.is_none());
        assert!(!state.exists());
        let result = update(Some("new"), false).unwrap();
        assert!(result.verified);
        assert_eq!(
            fs::read_to_string(result.backup.unwrap()).unwrap(),
            original
        );
        assert_eq!(
            fs::read_to_string(&config).unwrap(),
            original.replace("\"old\"", "\"new\"")
        );
        assert!(update(Some("new"), false).unwrap().backup.is_none());
        assert!(update(None, false).unwrap().verified);
        assert_eq!(
            read_launch_options(&read_text(&config).unwrap(), "42").unwrap(),
            None
        );
        assert_eq!(
            read_launch_options(&read_text(&config).unwrap(), "43")
                .unwrap()
                .as_deref(),
            Some("keep")
        );
    }
}
