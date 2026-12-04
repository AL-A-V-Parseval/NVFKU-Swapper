use nvfku::{journal, transaction::GameLock};
use serde_json::{json, Value};
use std::{fs, os::unix::fs::symlink, path::Path, process::Command};

fn cli(state: &Path, home: &Path, id: &str) -> (bool, Value) {
    let out = Command::new(env!("CARGO_BIN_EXE_nvfku"))
        .env("HOME", home)
        .arg("--json")
        .arg("--state-dir")
        .arg(state)
        .args(["rollback", id])
        .output()
        .unwrap();
    (
        out.status.success(),
        serde_json::from_slice(&out.stdout).unwrap(),
    )
}

#[test]
fn journal_is_reversed_in_order_and_retries_only_unfinished_steps() {
    let temp = tempfile::tempdir().unwrap();
    let game = temp.path().join("game");
    let state = temp.path().join("state");
    fs::create_dir(&game).unwrap();
    let target = game.join("settings.ini");
    let created = game.join("new.dll");
    fs::write(&target, b"original").unwrap();
    let mut lock = GameLock::for_install(&state, &game).unwrap();
    let mut writer = journal::Writer::begin(&mut lock, "a1").unwrap();
    let id = writer.id().to_owned();
    writer
        .replace(&target, &b"first"[..], "fixture", false)
        .unwrap();
    writer
        .replace(&target, &b"second"[..], "fixture", false)
        .unwrap();
    writer
        .replace(&created, &b"new"[..], "fixture", false)
        .unwrap();
    let manifest = writer.finish().unwrap();
    drop(lock);
    fs::write(&target, b"user edit").unwrap();
    let (ok, first) = cli(&state, temp.path(), &id);
    assert!(!ok);
    assert_eq!(first["ok"], false);
    assert_eq!(first["failed"].as_array().unwrap().len(), 1);
    assert!(!created.exists());
    assert_eq!(fs::read(&target).unwrap(), b"user edit");
    let saved: Value = serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
    assert_eq!(saved["rollback_started"], true);
    assert_eq!(saved["operations"][2]["rollback_done"], true);
    assert_eq!(saved["operations"][1]["rollback_done"], false);
    assert!(GameLock::for_install(&state, &game).is_err());
    fs::write(&target, b"second").unwrap();
    fs::write(&created, b"unrelated new file").unwrap();
    let (ok, second) = cli(&state, temp.path(), &id);
    assert!(ok, "{second}");
    assert_eq!(second["report"].as_array().unwrap().len(), 2);
    assert_eq!(fs::read(target).unwrap(), b"original");
    assert_eq!(fs::read(created).unwrap(), b"unrelated new file");
    assert_eq!(
        cli(&state, temp.path(), &id),
        (
            true,
            json!({"ok":true,"report":["already rolled back"],"failed":[]})
        )
    );
}

#[test]
fn refuses_unsafe_backup_paths_and_external_changes() {
    let temp = tempfile::tempdir().unwrap();
    let game = temp.path().join("game");
    fs::create_dir(&game).unwrap();
    let state = temp.path().join("state");
    let directory = state.join("backups/game/id");
    fs::create_dir_all(directory.join("files")).unwrap();
    let outside = temp.path().join("outside");
    fs::write(&outside, b"untouched").unwrap();
    let target = game.join("target");
    fs::write(&target, b"installed").unwrap();
    symlink(temp.path(), directory.join("files/alias")).unwrap();
    for operation in [
        json!({"kind":"replaced","path":target,"backup":"files/../../outside"}),
        json!({"kind":"replaced","path":target,"backup":"files/alias/outside"}),
        json!({"kind":"created","path":outside,"external":true}),
    ] {
        fs::write(directory.join("manifest.json"), json!({"version":1,"id":"id","game_key":"game","game_dir":game,"route":"a1","operations":[operation]}).to_string()).unwrap();
        let (ok, report) = cli(&state, temp.path(), "id");
        assert!(!ok);
        assert_eq!(report["failed"].as_array().unwrap().len(), 1);
        assert_eq!(fs::read(&target).unwrap(), b"installed");
        assert_eq!(fs::read(&outside).unwrap(), b"untouched");
    }
    assert!(!cli(&state, temp.path(), "../id").0);
}

#[test]
fn rust_restores_actual_python_journal() {
    let Some(python) = std::env::var_os("NVFKU_TEST_REFERENCE_PYTHON") else {
        return;
    };
    let temp = tempfile::tempdir().unwrap();
    let game = temp.path().join("game");
    fs::create_dir(&game).unwrap();
    let state = temp.path().join("state");
    let target = game.join("settings.ini");
    fs::write(&target, b"original").unwrap();
    let link = game.join("link.dll");
    symlink("missing-original.dll", &link).unwrap();
    let out = Command::new(python).env("HOME", temp.path()).env("PYTHONDONTWRITEBYTECODE", "1")
        .env("PYTHONPATH", concat!(env!("CARGO_MANIFEST_DIR"), "/../engine"))
        .arg("-c").arg("from pathlib import Path\nimport sys\nfrom nvfku.journal import FileJournal\nclass Paths:\n def backups_root(self): return Path(sys.argv[1]) / 'backups'\ngame = Path(sys.argv[2])\njournal = FileJournal(Paths(), game, 'a1')\njournal.write_text(game / 'settings.ini', 'installed')\njournal.write_text(game / 'link.dll', 'installed')\njournal.write_text(game / 'created/nested/new.dll', 'installed')\njournal.finish()\nprint(journal.journal_id)")
        .arg(&state).arg(&game).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let id = String::from_utf8(out.stdout).unwrap();
    let (ok, report) = cli(&state, temp.path(), id.trim());
    assert!(ok, "{report}");
    assert_eq!(fs::read(target).unwrap(), b"original");
    assert_eq!(
        fs::read_link(link).unwrap(),
        Path::new("missing-original.dll")
    );
    assert!(!game.join("created").exists());
}
