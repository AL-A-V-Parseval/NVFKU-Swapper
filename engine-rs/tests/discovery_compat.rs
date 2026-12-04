use serde_json::{json, Value};
use std::{fs, process::Command};

// Header and import metadata only; the test never runs this file.
fn fixture_pe(import: &str) -> Vec<u8> {
    let size = 41 + import.len();
    let mut buf = vec![0; 512 + size];
    buf[0..2].copy_from_slice(b"MZ");
    buf[64..68].copy_from_slice(b"PE\0\0");
    for (off, value) in [(68, 0x8664u16), (70, 1), (84, 240), (88, 0x20b)] {
        buf[off..off + 2].copy_from_slice(&value.to_le_bytes());
    }
    for (off, value) in [
        (60, 64u32),
        (208, 4096),
        (212, 40),
        (336, size as u32),
        (340, 4096),
        (344, size as u32),
        (348, 512),
        (524, 4136),
    ] {
        buf[off..off + 4].copy_from_slice(&value.to_le_bytes());
    }
    buf[552..552 + import.len()].copy_from_slice(import.as_bytes());
    buf
}

#[test]
fn discovers_steam_and_manual_games_without_touching_real_state() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let steam = tmp.path().join("Steam");
    let state = tmp.path().join("state");
    let install = steam.join("steamapps/common/A Game");
    let manual = tmp.path().join("B Game");
    for path in [&home, &state, &install, &manual] {
        fs::create_dir_all(path).unwrap();
    }
    fs::write(install.join("Game.exe"), fixture_pe("d3d12.dll")).unwrap();
    fs::write(manual.join("Game.exe"), fixture_pe("vulkan-1.dll")).unwrap();
    fs::write(
        steam.join("steamapps/appmanifest_42.acf"),
        r#""AppState" { "appid" "42" "name" "A Game" "installdir" "A Game" }"#,
    )
    .unwrap();
    fs::write(
        state.join("added-games.json"),
        json!({"version":1,"folders":[manual]}).to_string(),
    )
    .unwrap();
    let argv = |cmd: &mut Command| {
        cmd.env("HOME", &home)
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .arg("--state-dir")
            .arg(&state)
            .arg("--steam-root")
            .arg(&steam)
            .arg("--json");
    };
    let run = |args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_nvfku"));
        argv(&mut cmd);
        cmd.args(args).output().unwrap()
    };
    fs::write(install.join("dxgi.dll"), b"existing proxy").unwrap();
    let scan_cache = state.join("scan-cache-rust-v1.json");
    let legacy_cache = state.join("scan-cache.json");
    fs::write(&legacy_cache, "{}\n").unwrap();
    let scan = run(&["scan", "--routable"]);
    assert!(scan.status.success());
    let games: Vec<Value> = serde_json::from_slice(&scan.stdout).unwrap();
    assert_eq!(games.len(), 2);
    assert_eq!(games[0]["appid"], "42");
    assert_eq!(games[0]["bitness"], 64);
    assert_eq!(games[0]["rendering_api"], "DirectX 12");
    assert_eq!(games[1]["rendering_api"], "Vulkan");
    assert!(games[1]["appid"].as_str().unwrap().starts_with("folder-"));
    let terminal = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_nvfku"))
            .env("HOME", &home)
            .arg("--state-dir")
            .arg(&state)
            .arg("--steam-root")
            .arg(&steam)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{:?}", out);
        String::from_utf8(out.stdout).unwrap()
    };
    let table = terminal(&["--verbose", "scan", "--filter", "42"]);
    assert!(table.contains("1 games\n"));
    assert!(table.lines().nth(1).unwrap().contains("bits"));
    assert!(table.contains("DirectX 12"));
    assert!(table.contains("          exe  "));
    assert!(table.contains("          why  "));
    let details = terminal(&["show", "steam-42"]);
    for line in [
        "bitness       64",
        "proton prefix (none)",
        "native DLSS   none",
        "DLSS NR model none",
        "A1 bridge        viable",
        "A2 optiscaler    not viable",
    ] {
        assert!(details.contains(line), "missing {line:?}: {details}");
    }
    let mut cached: Value = serde_json::from_slice(&fs::read(&scan_cache).unwrap()).unwrap();
    let key = steam.join("steamapps/appmanifest_42.acf");
    let key = key.to_str().unwrap();
    cached[key]["game"]["api_evidence"] = json!(["cache hit fixture"]);
    fs::write(&scan_cache, cached.to_string()).unwrap();
    let hit = run(&["scan", "--filter", "42"]);
    let hit: Vec<Value> = serde_json::from_slice(&hit.stdout).unwrap();
    assert_eq!(hit[0]["api_evidence"], json!(["cache hit fixture"]));
    // Resolution for show/plan/install must not trust even a fresh scan entry.
    let show = run(&["show", "steam-42"]);
    assert!(show.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&show.stdout).unwrap(),
        games[0]
    );
    let missing = run(&["show", "not present"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(missing.stdout.is_empty());

    let steam_art = steam.join("appcache/librarycache/42");
    fs::create_dir_all(&steam_art).unwrap();
    fs::write(
        steam_art.join("library_600x900_schinese.jpg"),
        b"cover fixture",
    )
    .unwrap();
    let list_art = || {
        let output = run(&["artwork", "--cached-only"]);
        assert!(output.status.success(), "{:?}", output);
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    assert_eq!(list_art()["artwork"]["42"], Value::Null);
    let cover = run(&["artwork", "steam-42"]);
    assert!(cover.status.success(), "{:?}", cover);
    let cover: Value = serde_json::from_slice(&cover.stdout).unwrap();
    assert_eq!(cover["found"], 1);
    assert_eq!(cover["total"], 1);
    assert_eq!(cover["games"][0]["source"], "cache");
    assert_eq!(cover["games"][0]["localised"], true);
    assert_eq!(list_art()["artwork"]["42"], cover["games"][0]["path"]);
    let legacy_cover = state.join("artwork/legacy.jpg");
    fs::write(&legacy_cover, b"legacy").unwrap();
    fs::write(
        state.join("artwork/index.json"),
        json!({"42": {"path": legacy_cover}}).to_string(),
    )
    .unwrap();
    assert_eq!(list_art()["artwork"]["42"], json!(legacy_cover));
    assert_eq!(
        run(&["artwork", "--cached-only", "not present"])
            .status
            .code(),
        Some(1)
    );

    // The cached rate-limit marker prevents a network request in this fixture.
    fs::create_dir_all(state.join("cache")).unwrap();
    fs::write(
        state.join("cache/rolling.json"),
        r#"{"_rate_limited_until":4102444800.0}"#,
    )
    .unwrap();
    let preview = run(&["plan", "steam-42", "a2"]);
    assert_eq!(
        preview.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let plans: Vec<Value> = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(plans.len(), 1);
    assert_eq!(plans[0]["route"], "a2");
    assert_eq!(plans[0]["viable"], false);
    assert_eq!(
        plans[0]["launch_options"],
        r#"WINEDLLOVERRIDES="winmm=n,b" %command%"#
    );
    assert_eq!(plans[0]["missing"][0]["what"], "nvngx_dlssnr.dll");
    assert_eq!(plans[0]["prerequisite"], Value::Null);

    let both = run(&["--language", "zh", "plan", "steam-42"]);
    assert_eq!(
        both.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&both.stderr)
    );
    let plans: Vec<Value> = serde_json::from_slice(&both.stdout).unwrap();
    assert_eq!(plans.len(), 2);
    assert_eq!(plans[0]["route"], "a1");
    assert_eq!(plans[1]["route"], "a2");
    let prerequisite = &plans[0]["prerequisite"];
    assert_eq!(prerequisite["route"], "reshade");
    assert!(prerequisite["checks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["name"] == "渲染 API"));
    assert!(prerequisite["actions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["destination"]
            .as_str()
            .unwrap()
            .contains("--headless --api dxgi")));
    let vulkan = run(&["plan", games[1]["appid"].as_str().unwrap(), "a1"]);
    assert_eq!(vulkan.status.code(), Some(2));
    let plans: Vec<Value> = serde_json::from_slice(&vulkan.stdout).unwrap();
    assert_eq!(plans.len(), 1);
    assert_eq!(plans[0]["route"], "a1");
    assert_eq!(plans[0]["prerequisite"]["viable"], false);
    let selector = games[1]["appid"].as_str().unwrap();
    let preview = run(&["reshade", selector]);
    assert_eq!(preview.status.code(), Some(2));
    let preview: Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(preview["ok"], true);
    assert_eq!(preview["needs_confirmation"], true);
    assert_eq!(preview["plan"]["route"], "reshade");
    assert_eq!(preview["plan"]["viable"], false);
    let refused = run(&["reshade", selector, "--yes"]);
    assert_eq!(refused.status.code(), Some(1));
    let refused: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(refused["ok"], false);
    assert!(refused["refused"].as_str().unwrap().contains("preflight"));
    assert!(!manual.join("dxgi.dll").exists());
    assert!(!install.join("winmm.dll").exists());
    assert!(!install.join("OptiScaler.ini").exists());
    assert_eq!(
        fs::read(install.join("dxgi.dll")).unwrap(),
        b"existing proxy"
    );

    for (key, game_dir) in [
        ("42", steam.join("steamapps/common/../common/A Game")),
        ("other", manual.clone()),
    ] {
        let journal = state.join("backups").join(key).join("fixture");
        fs::create_dir_all(&journal).unwrap();
        fs::write(journal.join("manifest.json"), json!({"id": key, "game_key": key, "game_dir": game_dir, "route": "a1", "rolled_back": true, "operations": [{"rollback_done":true}]}).to_string()).unwrap();
    }
    let history = run(&["backups", "steam-42"]);
    assert!(history.status.success());
    let rows: Vec<Value> = serde_json::from_slice(&history.stdout).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], "42");
    assert_eq!(rows[0]["rollback_started"], true);

    let manual_arg = manual.to_str().unwrap();
    let added = run(&["games", manual_arg]);
    assert!(added.status.success());
    let added: Value = serde_json::from_slice(&added.stdout).unwrap();
    assert_eq!(added["key"], games[1]["appid"]);
    let registered = run(&["games", "--list"]);
    let registered: Value = serde_json::from_slice(&registered.stdout).unwrap();
    assert_eq!(registered["folders"], json!([manual]));
    let invalid = run(&["games", home.to_str().unwrap()]);
    assert_eq!(invalid.status.code(), Some(2));

    // Optional differential check with the legacy checkout, not a Rust runtime dependency.
    if let Some(python) = std::env::var_os("NVFKU_TEST_REFERENCE_PYTHON") {
        let mut cmd = Command::new(python);
        cmd.env(
            "PYTHONPATH",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../engine"),
        )
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .args(["-m", "nvfku"]);
        argv(&mut cmd);
        let reference = cmd.args(["scan", "--routable"]).output().unwrap();
        assert!(
            reference.status.success(),
            "{}",
            String::from_utf8_lossy(&reference.stderr)
        );
        assert_eq!(
            serde_json::from_slice::<Vec<Value>>(&reference.stdout).unwrap(),
            games
        );
    }
    assert!(run(&["games", "--remove", manual_arg]).status.success());
    assert_eq!(
        run(&["games", "--remove", manual_arg]).status.code(),
        Some(1)
    );
    let added = run(&["games", manual_arg]);
    assert!(added.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&added.stdout).unwrap()["key"],
        games[1]["appid"]
    );
    fs::write(state.join("added-games.json"), "invalid json").unwrap();
    assert_eq!(run(&["games", manual_arg]).status.code(), Some(2));
    assert_eq!(
        fs::read_to_string(state.join("added-games.json")).unwrap(),
        "invalid json"
    );

    let blocked = run(&["install", "steam-42", "a2", "--yes", "--skip-download"]);
    assert_eq!(blocked.status.code(), Some(2));
    let blocked: Value = serde_json::from_slice(&blocked.stdout).unwrap();
    assert_eq!(blocked["ok"], false);
    assert_eq!(blocked["plan"]["viable"], false);
    assert!(blocked["blockers"].is_array());
    assert!(!install.join("winmm.dll").exists());
    let absent = run(&["install", "absent", "a2", "--yes", "--skip-download"]);
    assert_eq!(absent.status.code(), Some(1));
    let absent: Value = serde_json::from_slice(&absent.stdout).unwrap();
    assert_eq!(absent["ok"], false);
    assert!(absent["error"]
        .as_str()
        .unwrap()
        .contains("no game matching"));

    // Exercise the real CLI and production size gate with inert fixture bytes.
    use nvfku::{model, providers, rolling};
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
    let cache = state.join("cache");
    let model_path = install.join(model::NAME);
    fs::File::create(&model_path)
        .unwrap()
        .set_len(model::TESTED_SIZE)
        .unwrap();
    let exe_dlss = install.join("nvngx_dlss.dll");
    fs::write(&exe_dlss, b"fixture DLSS").unwrap();
    let component = rolling::Resolver::new(&cache)
        .resolve("optiscaler", None, 1.0, |_| {
            panic!("seeded rate-limit marker should suppress lookup")
        })
        .unwrap();
    assert_eq!(component.id, "optiscaler");
    let mut writer = ArchiveWriter::new(std::io::Cursor::new(Vec::new())).unwrap();
    writer
        .push_archive_entry(
            ArchiveEntry::new_file("DX12/OptiScaler.dll"),
            Some(&b"fixture DLL"[..]),
        )
        .unwrap();
    let archive = writer.finish().unwrap().into_inner();
    let mut component = component;
    component.size = Some(archive.len() as u64);
    fs::write(
        cache.join("rolling.json"),
        json!({"optiscaler:None": {"at": 1, "component": component}}).to_string(),
    )
    .unwrap();
    let run_install = |flags: &[&str], status| {
        let mut args = vec!["install", "steam-42", "a2", "--skip-download"];
        args.extend_from_slice(flags);
        let out = run(&args);
        assert_eq!(
            out.status.code(),
            Some(status),
            "stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    assert_eq!(run_install(&[], 3)["needs_confirmation"], true);
    assert!(
        run_install(&["--yes", "--working-scale", "-1"], 2)["refused"]
            .as_str()
            .unwrap()
            .contains("between 25 and 100")
    );
    assert!(run_install(&["--yes"], 2)["refused"]
        .as_str()
        .unwrap()
        .contains("missing or invalid in cache"));
    assert!(!install.join("winmm.dll").exists());
    providers::fetch(&component, &cache, false, |_| Ok(archive.as_slice())).unwrap();
    assert!(scan_cache.is_file());
    let reference_cache = fs::read(&legacy_cache).unwrap();
    let installed = run_install(&["--yes", "--working-scale", "77"], 0);
    assert!(
        !scan_cache.exists(),
        "successful install must invalidate scan data"
    );
    assert!(run(&["scan"]).status.success());
    assert!(scan_cache.is_file());
    assert_eq!(installed["ok"], true);
    assert_eq!(fs::read(install.join("winmm.dll")).unwrap(), b"fixture DLL");
    assert!(fs::read_to_string(install.join("OptiScaler.ini"))
        .unwrap()
        .contains("WorkingScale=77"));
    let journal = installed["result"]["journal_id"].as_str().unwrap();
    let undone = run(&["rollback", journal]);
    assert!(
        undone.status.success(),
        "{}",
        String::from_utf8_lossy(&undone.stdout)
    );
    assert!(!install.join("winmm.dll").exists());
    assert!(!install.join("OptiScaler.ini").exists());
    assert!(!scan_cache.exists(), "rollback must invalidate scan data");
    assert_eq!(fs::read(&legacy_cache).unwrap(), reference_cache);
    let before_prefix = run(&["scan", "--filter", "42"]);
    let before_prefix: Vec<Value> = serde_json::from_slice(&before_prefix.stdout).unwrap();
    assert!(before_prefix[0]["proton_prefix"].is_null());
    let prefix = steam.join("steamapps/compatdata/42/pfx");
    fs::create_dir_all(&prefix).unwrap();
    let changed = run(&["scan", "--filter", "42"]);
    let changed: Vec<Value> = serde_json::from_slice(&changed.stdout).unwrap();
    assert_eq!(changed[0]["proton_prefix"], json!(prefix));
    // A1 previews without downloads, and refuses a missing offline artifact
    // before writing anything. A fake process inventory is used for preview
    // only: actual journaled writes always check the real process table.
    let proc = tmp.path().join("proc");
    fs::create_dir(&proc).unwrap();
    let steam_config = steam.join("userdata/1/config/localconfig.vdf");
    fs::create_dir_all(steam_config.parent().unwrap()).unwrap();
    let original = r#"UserLocalConfigStore { Software { Valve { Steam { apps { 42 { LaunchOptions "old" } } } } } }"#;
    fs::write(&steam_config, original).unwrap();
    let launch = run(&["launch-options", "steam-42"]);
    assert!(
        launch.status.success(),
        "{}",
        String::from_utf8_lossy(&launch.stderr)
    );
    let launch: Value = serde_json::from_slice(&launch.stdout).unwrap();
    assert_eq!(launch["appid"], "42");
    assert_eq!(launch["launch_options"], "old");
    assert!(launch["steam_running"].is_boolean());
    let bad_config = run(&[
        "launch-options",
        "steam-42",
        "--config",
        steam_config.parent().unwrap().to_str().unwrap(),
    ]);
    assert_eq!(bad_config.status.code(), Some(2));
    let refused_config: Value = serde_json::from_slice(&bad_config.stdout).unwrap();
    assert_eq!(refused_config["ok"], false);
    assert_eq!(fs::read_to_string(&steam_config).unwrap(), original);
    assert!(!state.join("steam-config-backups").exists());
    let a1 = |flags: &[&str], code| {
        let mut args = vec![
            "install",
            "steam-42",
            "a1",
            "--skip-download",
            "--no-upstream-verify",
            "--proc-root",
            proc.to_str().unwrap(),
        ];
        args.extend_from_slice(flags);
        let out = run(&args);
        assert_eq!(
            out.status.code(),
            Some(code),
            "stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let confirmation = a1(&[], 3);
    assert_eq!(confirmation["needs_confirmation"], true);
    assert_eq!(confirmation["plan"]["route"], "a1");
    assert_eq!(confirmation["plan"]["prerequisite"], Value::Null);
    assert_eq!(confirmation, a1(&["--with-reshade"], 3));
    let fake_client = proc.join("42");
    fs::create_dir(&fake_client).unwrap();
    fs::write(fake_client.join("cmdline"), b"/fake/ubuntu12_32/steam\0").unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_nvfku"));
    argv(&mut cmd);
    let out = cmd
        .env("NVFKU_PROC_ROOT", &proc)
        .args(["install", "steam-42", "a1", "--skip-download", "--yes"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let blocked: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(blocked["plan"]["steam_running"], true);
    assert!(blocked["refused"]
        .as_str()
        .unwrap()
        .contains("Steam is running"));
    fs::write(fake_client.join("cmdline"), []).unwrap();
    assert!(a1(&["--yes"], 2)["refused"]
        .as_str()
        .unwrap()
        .contains("missing or invalid in cache"));
    assert_eq!(fs::read_to_string(steam_config).unwrap(), original);
    assert!(!install.join("dlss5-bridge.cfg").exists());
    assert_eq!(fs::metadata(model_path).unwrap().len(), model::TESTED_SIZE);
    assert_eq!(
        fs::read(install.join("dxgi.dll")).unwrap(),
        b"existing proxy"
    );
}
