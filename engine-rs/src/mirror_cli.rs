//! Checkout/package-local model mirror, independent of the download cache.
use nvfku::{model, weights};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::ExitCode,
};

#[derive(Clone, Copy)]
pub enum Action {
    Status,
    Sync,
    Prune,
}

fn root() -> io::Result<PathBuf> {
    let executable = env::current_exe()?.canonicalize()?;
    executable
        .ancestors()
        .skip(1)
        .find(|p| {
            p.join("engine-rs/Cargo.toml").is_file()
                || (p.join("app/nvfku-engine") == executable && p.join("nvfku-cli").is_file())
        })
        .map(Path::to_path_buf)
        .ok_or_else(|| io::Error::other("could not locate the checkout or packaged model mirror"))
}

fn directory(root: &Path, create: bool) -> io::Result<PathBuf> {
    let mut path = root.to_path_buf();
    for name in ["vendor", "weights"] {
        path.push(name);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => (),
            Ok(_) => {
                return Err(io::Error::other(
                    "model mirror parent is not a real directory",
                ))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound && create => fs::create_dir(&path)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
    }
    Ok(path)
}

fn measure(path: &Path, limit: u64) -> io::Result<(u64, String)> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("model mirror is not a regular file"));
    }
    let mut hash = Sha256::new();
    let size = io::copy(&mut file.take(limit + 1), &mut hash)?;
    if size > limit {
        return Err(io::Error::other("model exceeds verification size limit"));
    }
    Ok((size, format!("{:x}", hash.finalize())))
}

fn status(target: &Path, build: &weights::Build) -> Value {
    let meta = fs::symlink_metadata(target).ok();
    let measured = measure(target, build.size * 2).ok();
    let verified = measured
        .as_ref()
        .is_some_and(|(size, digest)| *size == build.size && digest == build.sha256);
    json!({"path": meta.as_ref().map(|_| target), "present": meta.is_some(), "verified": verified,
        "size": measured.as_ref().map(|p| p.0).or_else(|| meta.map(|m| m.len())),
        "sha256": measured.map(|p| p.1), "url": build.url})
}

fn operate(
    root: &Path,
    action: Action,
    build: &weights::Build,
    fetch: impl FnOnce() -> io::Result<PathBuf>,
) -> io::Result<Value> {
    let mut dir = directory(root, false)?;
    let target = dir.join(model::NAME);
    if matches!(action, Action::Status) {
        return Ok(status(&target, build));
    }
    if matches!(action, Action::Prune) {
        let removed = match fs::remove_file(&target) {
            Ok(()) => {
                fs::File::open(&dir)?.sync_all()?;
                true
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(e),
        };
        return Ok(json!({"ok": true, "removed": removed, "path": target}));
    }
    let mut current = status(&target, build);
    if current["verified"] != true {
        let source = fetch()?;
        dir = directory(root, true)?;
        let mut scratch = tempfile::NamedTempFile::new_in(&dir)?;
        io::copy(
            &mut fs::File::open(source)?.take(build.size + 1),
            &mut scratch,
        )?;
        scratch.as_file().sync_all()?;
        if measure(scratch.path(), build.size)? != (build.size, build.sha256.into()) {
            return Err(io::Error::other(
                "vendored copy does not match the pinned size and SHA-256",
            ));
        }
        scratch.persist(&target)?;
        fs::File::open(&dir)?.sync_all()?;
        current = status(&target, build);
        if current["verified"] != true {
            return Err(io::Error::other(
                "could not verify the published model mirror",
            ));
        }
    }
    current["ok"] = true.into();
    Ok(current)
}

pub fn run(action: Action, state: &Path, json_output: bool) -> ExitCode {
    match root().and_then(|root| {
        operate(&root, action, &weights::BUILDS[0], || {
            weights::download(&state.join("cache"))
        })
    }) {
        Ok(payload) => {
            if json_output {
                println!("{payload:#}");
            } else if matches!(action, Action::Prune) {
                println!(
                    "{} {}",
                    if payload["removed"] == true {
                        "removed"
                    } else {
                        "nothing to remove at"
                    },
                    payload["path"].as_str().unwrap_or_default()
                );
            } else if payload["verified"] == true {
                println!(
                    "verified model mirror: {}\n  sha256 {}",
                    payload["path"].as_str().unwrap_or_default(),
                    payload["sha256"].as_str().unwrap_or_default()
                );
            } else {
                println!("model mirror is absent or unverified; run `nvfku model --mirror-sync`");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            if json_output {
                println!("{}", json!({"ok": false, "error": e.to_string()}));
            } else {
                eprintln!("model: {e}");
            }
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn verifies_before_replacing_and_prunes_only_the_mirror() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let source = root.join("cache.dll");
        let mut build = weights::BUILDS[0];
        build.size = 4;
        let digest = format!("{:x}", Sha256::digest(b"good"));
        // Build metadata is static in production; lend the fixture's digest for the test.
        build.sha256 = digest.leak();
        let run = |action| operate(root, action, &build, || Ok(source.clone()));
        assert_eq!(run(Action::Status).unwrap()["path"], Value::Null);
        fs::write(&source, b"good").unwrap();
        assert_eq!(run(Action::Sync).unwrap()["verified"], true);
        assert_eq!(
            operate(root, Action::Sync, &build, || panic!(
                "verified mirror must not fetch"
            ))
            .unwrap()["ok"],
            true
        );
        let target = root.join("vendor/weights").join(model::NAME);
        fs::write(&target, b"old").unwrap();
        fs::write(&source, b"oops").unwrap();
        assert!(run(Action::Sync).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"old");
        assert_eq!(run(Action::Prune).unwrap()["removed"], true);
        assert_eq!(run(Action::Prune).unwrap()["removed"], false);
        assert_eq!(fs::read(&source).unwrap(), b"oops");
    }
}
