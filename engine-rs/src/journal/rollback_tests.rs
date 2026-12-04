use super::*;
use sha2::{Digest, Sha256};

#[test]
fn journaled_launch_options_preserve_other_games_and_restore_original_bytes() {
    use crate::{journal::Writer, transaction::GameLock};
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let game = tmp.path().join("game");
    let state = tmp.path().join("state");
    let steam = tmp.path().join("Steam");
    let proc = tmp.path().join("proc");
    let config = steam.join("userdata/1/config/localconfig.vdf");
    for dir in [&game, &proc, config.parent().unwrap()] {
        fs::create_dir_all(dir).unwrap();
    }
    let text = "\u{feff}UserLocalConfigStore { Software { Valve { Steam { apps {\r\n\t42 { LaunchOptions \"old\" }\r\n\t43 { LaunchOptions \"leave alone\" }\r\n} } } } }\r\n";
    fs::write(&config, text).unwrap();
    fs::set_permissions(&config, fs::Permissions::from_mode(0o640)).unwrap();
    let id = {
        let mut guard = GameLock::for_install(&state, &game).unwrap();
        let mut writer = Writer::begin_for_game(&mut guard, "a1", "steam-42").unwrap();
        assert!(!writer
            .write_steam_launch_options_from(&steam, &proc, Some("old"), "old", Some(&config))
            .unwrap());
        assert!(writer
            .write_steam_launch_options_from(&steam, &proc, Some("old"), "new", Some(&config))
            .unwrap());
        let id = writer.id().to_owned();
        let manifest: Value =
            serde_json::from_slice(&fs::read(writer.finish().unwrap()).unwrap()).unwrap();
        assert_eq!(manifest["operations"].as_array().unwrap().len(), 1);
        let op = &manifest["operations"][0];
        assert_eq!(op["steam_config"], true);
        assert_eq!(op["external"], true);
        assert_eq!(
            op["pre_image"],
            format!("sha256:{}", digest(text.as_bytes()))
        );
        id
    };
    assert_eq!(
        fs::read_to_string(&config).unwrap(),
        text.replace("\"old\"", "\"new\"")
    );
    assert_eq!(
        fs::metadata(&config).unwrap().permissions().mode() & 0o777,
        0o640
    );
    assert!(rollback_from(&state, &id, Some(&steam), &proc).unwrap().ok);
    assert_eq!(fs::read_to_string(&config).unwrap(), text);
}

#[test]
fn launch_option_writer_refuses_running_client_stale_approval_and_ambiguous_account() {
    use crate::{journal::Writer, transaction::GameLock};
    let tmp = tempfile::tempdir().unwrap();
    let game = tmp.path().join("game");
    let steam = tmp.path().join("Steam");
    let proc = tmp.path().join("proc");
    let pid = proc.join("42");
    let config = steam.join("userdata/1/config/localconfig.vdf");
    let second = steam.join("userdata/2/config/localconfig.vdf");
    for dir in [
        &game,
        &pid,
        config.parent().unwrap(),
        second.parent().unwrap(),
    ] {
        fs::create_dir_all(dir).unwrap();
    }
    let text = r#"UserLocalConfigStore { Software { Valve { Steam { apps { 42 { LaunchOptions "old" } } } } } }"#;
    fs::write(&config, text).unwrap();
    fs::write(pid.join("cmdline"), b"/fixture/ubuntu12_32/steam\0").unwrap();
    for (index, expected, reason) in [
        (0, Some("old"), "Steam client is running"),
        (1, Some("stale"), "changed since approval"),
        (2, Some("old"), "several Steam accounts"),
        (3, Some("old"), "Steam account changed since approval"),
    ] {
        if index == 1 {
            fs::write(pid.join("cmdline"), b"/bin/unrelated\0").unwrap();
        }
        if index == 2 {
            fs::write(&second, text).unwrap();
        }
        if index == 3 {
            fs::remove_file(&second).unwrap();
        }
        let mut guard =
            GameLock::for_install(&tmp.path().join(format!("state{index}")), &game).unwrap();
        let mut writer = Writer::begin_for_game(&mut guard, "a1", "steam-42").unwrap();
        let error = writer
            .write_steam_launch_options_from(
                &steam,
                &proc,
                expected,
                "new",
                Some(if index == 3 { &second } else { &config }),
            )
            .unwrap_err();
        assert!(error.to_string().contains(reason), "{error}");
        assert_eq!(fs::read_to_string(&config).unwrap(), text);
    }
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[test]
fn restores_steam_only_after_client_exits_and_preserves_later_edits() {
    let temp = tempfile::tempdir().unwrap();
    let state = temp.path().join("state");
    let game = temp.path().join("game");
    let steam = temp.path().join("Steam");
    let config = steam.join("userdata/1/config/localconfig.vdf");
    let proc = temp.path().join("proc");
    let pid = proc.join("42");
    let journal = state.join("backups/1/recovery");
    for dir in [
        &game,
        config.parent().unwrap(),
        &pid,
        &journal.join("files"),
    ] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(pid.join("cmdline"), b"/anywhere/ubuntu12_64/steam\0").unwrap();
    fs::write(journal.join("files/pre"), b"old").unwrap();
    fs::write(&config, b"installed").unwrap();
    fs::write(journal.join("manifest.json"), serde_json::json!({
        "version": 1, "id":"recovery", "game_key":"1", "route":"a1", "game_dir":game,
        "operations":[{"kind":"replaced", "path":config, "backup":"files/pre", "sha256":digest(b"old"),
            "external":true, "steam_config":true, "post_image":format!("sha256:{}", digest(b"installed"))}]
    }).to_string()).unwrap();
    let run = || rollback_from(&state, "recovery", Some(&steam), &proc).unwrap();
    let running = run();
    assert!(!running.ok && running.failed[0].contains("Steam client is running"));
    assert_eq!(fs::read(&config).unwrap(), b"installed");
    fs::write(pid.join("cmdline"), b"/bin/unrelated\0").unwrap();
    fs::write(&config, b"user edit").unwrap();
    assert!(!run().ok);
    assert_eq!(fs::read(&config).unwrap(), b"user edit");
    fs::write(&config, b"installed").unwrap();
    assert!(run().ok);
    assert_eq!(fs::read(config).unwrap(), b"old");
}

#[test]
fn unsealed_profile_is_checkpointed_only_at_its_original_contents() {
    let temp = tempfile::tempdir().unwrap();
    let state = temp.path().join("state");
    let profile = state.join("profiles/1/a2.json");
    let game = temp.path().join("game");
    let journal = state.join("backups/1/recovery");
    let manifest = journal.join("manifest.json");
    for dir in [&game, profile.parent().unwrap(), &journal.join("files")] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(journal.join("files/pre"), b"before").unwrap();
    fs::write(&profile, b"edited").unwrap();
    fs::write(&manifest, serde_json::json!({
        "version":1,"id":"recovery","game_key":"1","route":"a2","game_dir":game,
        "operations":[{"kind":"replaced","path":profile,"backup":"files/pre","sha256":digest(b"before"),"external":true}]
    }).to_string()).unwrap();
    let report = rollback(&state, "recovery", None).unwrap();
    assert!(!report.ok && report.failed[0].contains("unsealed configuration may have changed"));
    assert_eq!(fs::read(&profile).unwrap(), b"edited");
    fs::write(&profile, b"before").unwrap();
    assert!(rollback(&state, "recovery", None).unwrap().ok);
    let data: Value = serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
    assert_eq!(data["operations"][0]["rollback_done"], true);
}
