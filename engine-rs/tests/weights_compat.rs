use serde_json::Value;
use std::{fs, process::Command};

#[test]
fn model_trailing_json_includes_state_initialization_errors() {
    let home = tempfile::tempdir().unwrap();
    fs::create_dir_all(home.path().join(".local/share/dlss5ctl")).unwrap();
    let state_file = home.path().join("not-a-directory");
    fs::write(&state_file, b"leave untouched").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_nvfku"))
        .env("HOME", home.path())
        .arg("--state-dir")
        .arg(&state_file)
        .args(["model", "--list", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let payload: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(payload["ok"], false);
    assert!(payload["error"]
        .as_str()
        .unwrap()
        .contains("cannot merge legacy state"));
    assert!(out.stderr.is_empty());
    assert_eq!(fs::read(state_file).unwrap(), b"leave untouched");
}

#[test]
fn model_catalogue_inspection_and_missing_file_match_reference() {
    let home = tempfile::tempdir().unwrap();
    let sample = home.path().join("sample.dll");
    fs::write(&sample, b"abc").unwrap();
    let env = |command: &mut Command| {
        command.env("HOME", home.path());
    };
    for (args, code) in [
        (vec!["model", "--list"], 0),
        (vec!["model", ""], 0),
        (vec!["model", "--list", "--json"], 0),
        (vec!["model", "missing-game"], 1),
        (vec!["model", "--verify", "~/sample.dll"], 0),
        (vec!["model", "--verify", "~/missing.dll"], 1),
    ] {
        let mut rust = Command::new(env!("CARGO_BIN_EXE_nvfku"));
        env(&mut rust);
        let rust = rust.arg("--json").args(&args).output().unwrap();
        assert_eq!(rust.status.code(), Some(code));
        if code == 1 {
            assert!(rust.stdout.is_empty());
            let prefix = if args[1] == "--verify" {
                "no such file:"
            } else {
                "no game matching"
            };
            assert!(String::from_utf8_lossy(&rust.stderr).starts_with(prefix));
        } else if args[1] == "--verify" {
            let value: Value = serde_json::from_slice(&rust.stdout).unwrap();
            assert_eq!(value["known"], false);
            assert_eq!(value["size"], 3);
            assert_eq!(
                value["sha256"],
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
            );
        } else {
            let value: Value = serde_json::from_slice(&rust.stdout).unwrap();
            assert_eq!(value["builds"].as_array().unwrap().len(), 4);
        }
    }
}
