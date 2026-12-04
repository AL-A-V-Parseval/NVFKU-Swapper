use nvfku::{journal::Writer, transaction::GameLock};
use serde_json::Value;
use std::{
    fs, io,
    os::unix::fs::{symlink, PermissionsExt},
    process::Command,
};

#[test]
fn python_can_undo_rust_writes_including_links_and_created_directories() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    let config = game.join("settings.ini");
    let target = game.join("proxy.dll");
    let external = root.path().join("other");
    let new = game.join("new/nested/file.txt");
    fs::write(&external, b"leave me alone").unwrap();
    fs::write(&config, b"original").unwrap();
    fs::set_permissions(&config, fs::Permissions::from_mode(0o640)).unwrap();
    symlink(&external, &target).unwrap();
    let mut lock = GameLock::for_install(&state, &game).unwrap();
    let mut writer = Writer::begin(&mut lock, "a1").unwrap();
    let id = writer.id().to_owned();
    writer
        .replace(&config, &b"new"[..], "fixture", false)
        .unwrap();
    writer
        .replace(&target, &b"proxy"[..], "fixture", false)
        .unwrap();
    writer
        .replace(&new, &b"created"[..], "fixture", false)
        .unwrap();
    writer.remove(&config, "fixture removal").unwrap();
    let manifest = writer.finish().unwrap();
    drop(lock);
    let doc: Value = serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
    assert_eq!(doc["version"], 1);
    assert_eq!(doc["finished"], true);
    assert_eq!(doc["operations"][0]["mode"], 0o100640);
    assert_eq!(
        doc["operations"][1]["pre_image"],
        format!("symlink:{}", external.display())
    );
    assert_eq!(doc["operations"][5]["post_image"], "absent");
    assert!(!config.exists());
    assert_eq!(fs::read(&target).unwrap(), b"proxy");
    assert_eq!(fs::read(&new).unwrap(), b"created");
    assert_eq!(fs::read(&external).unwrap(), b"leave me alone");

    if let Some(python) = std::env::var_os("NVFKU_TEST_REFERENCE_PYTHON") {
        let home = root.path().join("home");
        fs::create_dir(&home).unwrap();
        let result = Command::new(python)
            .env("HOME", home)
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env(
                "PYTHONPATH",
                concat!(env!("CARGO_MANIFEST_DIR"), "/../engine"),
            )
            .args(["-m", "nvfku", "--json", "--state-dir"])
            .arg(&state)
            .args(["rollback", &id])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(fs::read(&config).unwrap(), b"original");
        assert_eq!(
            fs::metadata(config).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert_eq!(fs::read_link(target).unwrap(), external);
        assert!(!game.join("new").exists());
    }
}

#[test]
fn unfinished_writer_records_preimage_and_blocks_another_install() {
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    let target = game.join("file");
    fs::write(&target, b"original").unwrap();
    let state = root.path().join("state");
    let mut lock = GameLock::for_install(&state, &game).unwrap();
    let id = {
        let mut writer = Writer::begin(&mut lock, "test").unwrap();
        writer
            .replace(&target, &b"replacement"[..], "fixture", false)
            .unwrap();
        writer.id().to_owned()
    };
    drop(lock);
    let error = GameLock::for_install(&state, &game).unwrap_err();
    assert!(error.to_string().contains(&id));
    let manifest = fs::read_dir(state.join("backups"))
        .unwrap()
        .map(Result::unwrap)
        .map(|entry| entry.path().join(&id))
        .find(|directory| directory.is_dir())
        .unwrap();
    let doc: Value =
        serde_json::from_slice(&fs::read(manifest.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(doc["finished"], false);
    let operation = &doc["operations"][0];
    assert_eq!(
        fs::read(manifest.join(operation["backup"].as_str().unwrap())).unwrap(),
        b"original"
    );
    assert_eq!(fs::read(target).unwrap(), b"replacement");
    assert!(operation["post_image"]
        .as_str()
        .unwrap()
        .starts_with("sha256:"));
}

#[test]
fn install_failure_compensates_without_reacquiring_lock() {
    use nvfku::journal::{install, InstallError};
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    let installed = game.join("nested/plugin");
    let error = install::<()>(&state, &game, "steam-42", "a2", None, |writer| {
        writer.replace(&installed, &b"fixture"[..], "fixture", false)?;
        writer.write_profile(
            serde_json::from_value(serde_json::json!({"proxy_name":"dxgi.dll"})).unwrap(),
        )?;
        assert_eq!(
            GameLock::acquire(&state, &game).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        Err(io::Error::other("fixture failure after first write"))
    })
    .unwrap_err();
    let InstallError::Failed {
        journal_id,
        recovery: Ok(report),
        ..
    } = error
    else {
        panic!("{error}");
    };
    assert!(report.ok, "{report:?}");
    assert!(!game.join("nested").exists());
    assert!(!state.join("profiles/steam-42/a2.json").exists());
    let manifest = state
        .join("backups/steam-42")
        .join(journal_id)
        .join("manifest.json");
    let saved: Value = serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
    assert_eq!(saved["rolled_back"], true);
    assert_eq!(saved["finished"], false);
    GameLock::for_install(&state, &game).unwrap();
}

#[test]
fn compensation_preserves_new_user_content_and_returns_recovery_id() {
    use nvfku::journal::{install, InstallError};
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    let installed = game.join("plugin");
    let error = install::<()>(&state, &game, "steam-42", "a2", None, |writer| {
        writer.replace(&installed, &b"fixture"[..], "fixture", false)?;
        fs::write(&installed, "edited by user")?;
        Err(io::Error::other("fixture failure after edit"))
    })
    .unwrap_err();
    assert!(error
        .to_string()
        .contains("rollback incomplete; run nvfku rollback"));
    let InstallError::Failed {
        journal_id,
        recovery: Ok(report),
        ..
    } = error
    else {
        panic!("{error}");
    };
    assert!(!report.ok);
    assert_eq!(fs::read(installed).unwrap(), b"edited by user");
    assert!(GameLock::for_install(&state, &game)
        .unwrap_err()
        .to_string()
        .contains(&journal_id));
}

#[test]
fn failed_source_read_does_not_change_target_or_mark_journal_finished() {
    struct FailedInput;
    impl io::Read for FailedInput {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("fixture input failure"))
        }
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    fs::create_dir(&game).unwrap();
    let target = game.join("file");
    fs::write(&target, b"original").unwrap();
    let state = root.path().join("state");
    let mut lock = GameLock::for_install(&state, &game).unwrap();
    let mut writer = Writer::begin(&mut lock, "test").unwrap();
    assert!(writer
        .replace(&target, FailedInput, "fixture", false)
        .is_err());
    assert!(writer.finish().is_err());
    assert_eq!(fs::read(&target).unwrap(), b"original");
    assert_eq!(fs::read_dir(game.clone()).unwrap().count(), 1);
    drop(lock);
    assert!(GameLock::for_install(&state, &game)
        .unwrap_err()
        .to_string()
        .contains("Incomplete transaction"));
}
