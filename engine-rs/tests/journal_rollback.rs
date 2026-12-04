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
fn restores_legacy_journal_with_text_link_backup_and_directory_chain() {
    use sha2::{Digest, Sha256};
    let digest = |data: &[u8]| format!("{:x}", Sha256::digest(data));
    let temp = tempfile::tempdir().unwrap();
    let game = temp.path().join("game");
    let state = temp.path().join("state");
    let journal = state.join("backups/steam-123/legacy");
    let backup = journal.join("files");
    let nested = game.join("created/nested");
    fs::create_dir_all(&backup).unwrap();
    fs::create_dir_all(&nested).unwrap();
    let target = game.join("settings.ini");
    let link = game.join("link.dll");
    let new = nested.join("new.dll");
    for path in [&target, &link, &new] {
        fs::write(path, b"installed").unwrap();
    }
    fs::write(backup.join("settings.ini"), b"original").unwrap();
    fs::write(backup.join("link.dll"), b"missing-original.dll").unwrap();
    fs::write(backup.join("link.dll.symlink"), b"missing-original.dll").unwrap();
    let post = format!("sha256:{}", digest(b"installed"));
    let manifest = json!({"version":1,"id":"legacy","game_key":"steam-123","game_dir":game,"route":"a1",
    "operations":[
        {"kind":"replaced","path":target,"backup":"files/settings.ini","size":8,"sha256":digest(b"original"),"post_image":post},
        {"kind":"replaced","path":link,"backup":"files/link.dll","pre_image":"symlink:missing-original.dll","post_image":post},
        {"kind":"mkdir","path":nested,"note":game},
        {"kind":"created","path":new,"post_image":post}
    ]});
    fs::write(journal.join("manifest.json"), manifest.to_string()).unwrap();
    let (ok, report) = cli(&state, temp.path(), "legacy");
    assert!(ok, "{report}");
    assert_eq!(fs::read(target).unwrap(), b"original");
    assert_eq!(
        fs::read_link(link).unwrap(),
        Path::new("missing-original.dll")
    );
    assert!(!game.join("created").exists());
}
