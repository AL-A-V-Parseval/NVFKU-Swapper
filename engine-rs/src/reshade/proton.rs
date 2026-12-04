//! Run a pinned installer against a staged game using a disposable Proton prefix.
use super::{ProtonRuntime, SETUP, SETUP_SHA256, SETUP_SIZE};
use std::{
    fs::{self, File},
    io::{self, Read},
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// Verify the exact private copy that will be executed. Invoke the installed
/// Proton launcher directly (its interpreter is a Proton dependency).
pub fn run_setup(
    runtime: &ProtonRuntime,
    steam_root: &Path,
    installer: &Path,
    staged_target: &Path,
    update: bool,
) -> io::Result<()> {
    let script = runtime.root.join("proton").canonicalize()?;
    let work = tempfile::tempdir()?;
    let executable = work.path().join(SETUP);
    let mut copy = File::options()
        .write(true)
        .create_new(true)
        .open(&executable)?;
    let size = io::copy(&mut File::open(installer)?.take(SETUP_SIZE + 1), &mut copy)?;
    drop(copy);
    if size != SETUP_SIZE || crate::providers::hash_file(&executable)?.1 != SETUP_SHA256 {
        return Err(io::Error::other(
            "ReShade installer changed since acquisition",
        ));
    }
    let data = work.path().join("compatdata");
    fs::create_dir(&data)?;
    let mut command = setup_command(
        &script,
        steam_root,
        &data,
        &executable,
        staged_target,
        update,
    )?;
    run_bounded(&mut command, Duration::from_secs(900))
}

fn setup_command(
    script: &Path,
    steam_root: &Path,
    data: &Path,
    installer: &Path,
    target: &Path,
    update: bool,
) -> io::Result<Command> {
    let target = target.canonicalize()?;
    let target = target
        .to_str()
        .ok_or_else(|| io::Error::other("ReShade target is not UTF-8"))?;
    if target.contains('\\') {
        return Err(io::Error::other(
            "ReShade target contains a Windows separator",
        ));
    }
    let mut command = Command::new(script);
    command
        .arg("run")
        .arg(installer)
        .args(["--headless", "--api", "dxgi"]);
    if update {
        command.args(["--state", "update"]);
    }
    command
        .arg(format!("Z:{}", target.replace('/', "\\")))
        .current_dir(data)
        .env("STEAM_COMPAT_CLIENT_INSTALL_PATH", steam_root)
        .env("STEAM_COMPAT_DATA_PATH", data)
        .env(
            "STEAM_COMPAT_INSTALL_PATH",
            script.parent().expect("absolute Proton path"),
        )
        .env("WINEPREFIX", data.join("pfx"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(command)
}

fn run_bounded(command: &mut Command, timeout: Duration) -> io::Result<()> {
    // Reap the parent on every path. Signal only the process group we create;
    // a disposable prefix keeps the runner out of the game's Wine session.
    let mut child = command.process_group(0).spawn()?;
    let group = -(child.id() as libc::pid_t);
    let start = Instant::now();
    loop {
        // Observe exit without reaping so the numeric group leader cannot be
        // recycled before cleanup. Nothing else in this process waits on it.
        // SAFETY: waitid initializes the supplied struct; WNOHANG leaves si_pid
        // zero when there is no exit to report (Linux/POSIX).
        let exited = unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            if libc::waitid(
                libc::P_PID,
                child.id(),
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            ) == 0
            {
                Ok(info.si_pid() != 0)
            } else {
                Err(io::Error::last_os_error())
            }
        };
        match exited {
            Ok(true) => {
                // SAFETY: the unreaped child still owns this group ID.
                unsafe { libc::kill(group, libc::SIGKILL) };
                let status = child.wait()?;
                return if status.success() {
                    Ok(())
                } else {
                    Err(io::Error::other(format!(
                        "Proton ReShade setup exited with {status}"
                    )))
                };
            }
            Ok(false) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(25)),
            Err(e) if e.kind() == io::ErrorKind::Interrupted && start.elapsed() < timeout => {
                continue
            }
            Err(e) if e.raw_os_error() == Some(libc::ECHILD) => return Err(e),
            result => {
                // SAFETY: the unreaped child is still the group leader.
                unsafe { libc::kill(group, libc::SIGKILL) };
                child.wait()?;
                return match result {
                    Err(e) => Err(e),
                    _ => Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "Proton ReShade setup timed out",
                    )),
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn passes_windows_target_as_one_argument_and_uses_private_prefix() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let target = root.join("Game With Spaces.exe");
        fs::write(&target, []).unwrap();
        let data = root.join("compatdata");
        let command = setup_command(
            &root.join("proton"),
            root,
            &data,
            &root.join(SETUP),
            &target,
            true,
        )
        .unwrap();
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(
            &args[2..7],
            &["--headless", "--api", "dxgi", "--state", "update"]
        );
        assert_eq!(
            args[7],
            OsStr::new(&format!(
                "Z:{}",
                target.display().to_string().replace('/', "\\")
            ))
        );
        assert!(command
            .get_envs()
            .any(|(k, v)| k == "WINEPREFIX" && v == Some(data.join("pfx").as_os_str())));
    }

    #[test]
    fn refuses_same_size_unpinned_setup_before_launch() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let script = root.join("proton");
        fs::write(&script, b"#!/bin/sh\nexit 42\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let installer = root.join(SETUP);
        File::create(&installer)
            .unwrap()
            .set_len(SETUP_SIZE)
            .unwrap();
        let runtime = ProtonRuntime {
            name: "fixture".into(),
            root: root.into(),
            prefix: root.join("live-prefix"),
            source: "test",
            needs_prefix_init: false,
        };
        let error =
            run_setup(&runtime, root, &installer, &root.join("Game.exe"), false).unwrap_err();
        assert_eq!(
            error.to_string(),
            "ReShade installer changed since acquisition"
        );
        assert!(!runtime.prefix.exists());
    }

    #[test]
    fn handles_success_failure_and_timeout() {
        run_bounded(&mut Command::new("/bin/true"), Duration::from_secs(2)).unwrap();
        assert!(
            run_bounded(&mut Command::new("/bin/false"), Duration::from_secs(2))
                .unwrap_err()
                .to_string()
                .contains("exited")
        );
        assert_eq!(
            run_bounded(
                Command::new("/bin/sleep").arg("60"),
                Duration::from_millis(40)
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::TimedOut
        );
    }
}
