use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn command(state: &Path, arguments: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_nvfku"));
    cmd.arg("--json")
        .arg("--state-dir")
        .arg(state)
        .arg("settings")
        .args(arguments);
    cmd
}

fn document(output: Output) -> Value {
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn reads_and_patches_version_one_settings_using_the_existing_cli_contract() {
    let state = tempfile::tempdir().unwrap();
    let path = state.path();
    let fresh = document(command(path, &[]).output().unwrap());
    assert_eq!(fresh["stored"], false);
    assert_eq!(fresh["settings"]["theme"], "system");
    assert!(!path.join("settings.json").exists());

    fs::write(
        path.join("settings.json"),
        r#"{"version":1,"theme":"dark","language":"zh","python_path":"/old/python","route_preference":{"805550":"a2"}}"#,
    )
    .unwrap();
    let old = document(command(path, &[]).output().unwrap());
    assert_eq!(old["stored"], true);
    assert_eq!(old["settings"]["theme"], "dark");

    let mut theme = command(path, &["--theme", "light"]).spawn().unwrap();
    let mut language = command(path, &["--language", "en"]).spawn().unwrap();
    assert!(theme.wait().unwrap().success());
    assert!(language.wait().unwrap().success());
    let saved = document(command(path, &[]).output().unwrap());
    assert_eq!(saved["settings"]["theme"], "light");
    assert_eq!(saved["settings"]["language"], "en");
    assert_eq!(saved["settings"]["python_path"], "/old/python");
    assert_eq!(saved["settings"]["route_preference"]["805550"], "a2");
}

#[test]
fn refuses_to_overwrite_an_unreadable_settings_document() {
    let state = tempfile::tempdir().unwrap();
    let file = state.path().join("settings.json");
    fs::write(&file, r#"{"version":2}"#).unwrap();
    let output = command(state.path(), &["--theme", "light"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["ok"], false);
    assert_eq!(fs::read_to_string(file).unwrap(), r#"{"version":2}"#);
}
