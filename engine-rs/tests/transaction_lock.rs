use nvfku::transaction::GameLock;
use std::{fs, os::unix::fs::symlink, process::Command};

#[test]
fn preflight_refuses_escape_and_symlink_parents_before_writing() {
    let temp = tempfile::tempdir().unwrap();
    let game = temp.path().join("game");
    fs::create_dir(&game).unwrap();
    let outside = temp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let source = outside.join("source");
    fs::write(&source, "payload").unwrap();
    symlink(&outside, game.join("alias")).unwrap();
    symlink(&source, game.join("leaf")).unwrap();
    let lock = GameLock::for_install(&temp.path().join("state"), &game).unwrap();
    let game = lock.game_dir();
    for path in [
        game.join("alias/payload"),
        game.join("../outside/payload"),
        game.join("leaf/child"),
        game.to_owned(),
        outside.join("payload"),
    ] {
        assert!(
            lock.preflight_files(&[&source], &[&path]).is_err(),
            "{}",
            path.display()
        );
    }
    lock.preflight_files(
        &[&source],
        &[&game.join("missing/file"), &game.join("leaf")],
    )
    .unwrap();
    assert!(lock.preflight_files(&[&outside], &[]).is_err());
    assert!(!game.join("missing").exists());
    assert_eq!(fs::read(&source).unwrap(), b"payload");
}

#[test]
fn legacy_partial_rollback_blocks_new_install_through_path_aliases() {
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("state");
    let game = tmp.path().join("game");
    fs::create_dir(&game).unwrap();
    let alias = tmp.path().join("alias");
    symlink(&game, &alias).unwrap();
    let directory = state.join("backups/game/old-transaction");
    fs::create_dir_all(&directory).unwrap();
    let manifest = directory.join("manifest.json");
    let mut body = serde_json::json!({"version":1, "id":"old-transaction", "game_key":"game", "game_dir":alias, "route":"a1", "finished":true, "operations":[{"rollback_done":true}]});
    fs::write(&manifest, body.to_string()).unwrap();
    let error = GameLock::for_install(&state, &game).unwrap_err();
    assert!(error
        .to_string()
        .contains("Incomplete transaction for this game: old-transaction"));
    drop(GameLock::acquire(&state, &game).unwrap());
    body["rolled_back"] = true.into();
    fs::write(manifest, body.to_string()).unwrap();
    GameLock::for_install(&state, &game).unwrap();
}

#[test]
fn canonical_aliases_contend_and_lock_releases_on_drop() {
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("state");
    let game = tmp.path().join("game");
    fs::create_dir(&game).unwrap();
    let alias = tmp.path().join("alias");
    symlink(&game, &alias).unwrap();
    let lock = GameLock::acquire(&state, &game).unwrap();
    let error = GameLock::acquire(&state, &alias).unwrap_err();
    assert!(error
        .to_string()
        .contains("Another install or rollback is active"));
    assert_eq!(lock.game_dir(), game.canonicalize().unwrap());
    let python = std::env::var_os("NVFKU_TEST_REFERENCE_PYTHON");
    if let Some(python) = python {
        let result = Command::new(python).env("PYTHONPATH", concat!(env!("CARGO_MANIFEST_DIR"), "/../engine")).env("PYTHONDONTWRITEBYTECODE", "1")
            .arg("-c").arg("from pathlib import Path\nimport sys\nfrom nvfku.plan import InstallRefused\nfrom nvfku.route.transaction import game_lock\nclass P:\n    def backups_root(self): return Path(sys.argv[1]) / 'backups'\ntry:\n    with game_lock(P(), sys.argv[2]): pass\nexcept InstallRefused: sys.exit(0)\nsys.exit(1)")
            .arg(&state).arg(&alias).output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    drop(lock);
    GameLock::acquire(&state, &alias).unwrap();
    assert_eq!(
        fs::read_dir(state.join("backups/.locks")).unwrap().count(),
        1
    );
}
