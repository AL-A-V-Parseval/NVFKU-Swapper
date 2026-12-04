use nvfku::optiscaler::{choose_payload, render_ini, seed_ini, select_proxy, PROXY_CHOICES};
use serde_json::{json, Value};
use std::{fs, os::unix::fs::symlink, path::Path, process::Command};

#[test]
fn merges_owned_keys_and_keeps_the_rest_of_the_ini() {
    let original = "; global comment\r\n[General]\r\nHook=custom\r\n\r\n[dlssnr]\r\nWorkingScale=25\r\n\r\nworkingscale=30\r\nUnknown=retain\r\n[Other]\r\nEnabled=false\r\n";
    let result = render_ini(Some(original), 73).unwrap();
    assert!(result.contains("; global comment\n[General]\nHook=custom"));
    assert_eq!(result.matches("WorkingScale=").count(), 1);
    assert!(result.contains("WorkingScale=73\n"));
    assert!(result.ends_with("Unknown=retain\n[Other]\nEnabled=false\n"));
    assert_eq!(render_ini(Some(&result), 73).unwrap(), result);
    for invalid in [24, 101] {
        assert!(render_ini(None, invalid).is_err());
    }
}

#[test]
fn only_reuses_an_owned_regular_proxy_and_refuses_unsafe_recorded_names() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    assert_eq!(select_proxy(dir, None, None).unwrap(), ("dxgi.dll", false));
    fs::write(dir.join("dxgi.dll"), b"existing").unwrap();
    assert_eq!(
        select_proxy(dir, Some("dxgi.dll"), None).unwrap(),
        ("winmm.dll", false)
    );
    assert_eq!(
        select_proxy(dir, Some("dxgi.dll"), Some("dxgi.dll")).unwrap(),
        ("dxgi.dll", true)
    );
    symlink("missing", dir.join("winmm.dll")).unwrap();
    assert_eq!(
        select_proxy(dir, Some("winmm.dll"), Some("winmm.dll")).unwrap(),
        ("d3d11.dll", false)
    );
    fs::create_dir(dir.join("d3d11.dll")).unwrap();
    fs::write(dir.join("d3d12.dll"), b"existing").unwrap();
    let error = select_proxy(dir, None, None).unwrap_err();
    assert!(PROXY_CHOICES
        .iter()
        .all(|name| error.to_string().contains(name)));
    assert!(select_proxy(dir, Some("../escape.dll"), Some("../escape.dll")).is_err());
}

#[test]
fn payload_selection_and_ini_match_reference_fixtures() {
    let archive_cases = [
        vec![
            "dxgi.dll",
            "DX11/OptiScaler.dll",
            "bundle/DX12/OptiScaler_x64.dll",
            "OpTiScAlEr.InI",
        ],
        vec!["dxgi.dll", "d3d11.dll"],
        vec!["dxgi.dll", "DX12/version.dll"],
        vec!["nested/nondescript.dll", "notes.txt"],
        vec!["docs/README.md"],
    ];
    let ini_cases = [
        None,
        Some(""),
        Some("[Inputs]\r\nChoice=foobar\r\n"),
        Some(
            "[dLsSnR]\n# user note\n  eNABLeD=false\n\nWorkingScale=80\nCustom=2\n[App]\nKeep=1\n",
        ),
    ];
    let actual = json!({
        "payloads": archive_cases.iter().map(|paths| choose_payload(paths, "d3d11.dll")).collect::<Vec<_>>(),
        "inis": ini_cases.iter().map(|text| render_ini(*text, 50).unwrap()).collect::<Vec<_>>(),
    });
    assert_eq!(
        actual["payloads"],
        json!([
            "bundle/DX12/OptiScaler_x64.dll",
            "dxgi.dll",
            "DX12/version.dll",
            "nested/nondescript.dll",
            null
        ])
    );
    assert_eq!(
        seed_ini(&archive_cases[0]),
        Some(Path::new("OpTiScAlEr.InI"))
    );
    let Some(python) = std::env::var_os("NVFKU_TEST_REFERENCE_PYTHON") else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let script = "import json,sys; from pathlib import Path; from nvfku.route.a2_optiscaler import _choose_proxy_source,render_ini; a,b=json.loads(sys.argv[1]); print(json.dumps({'payloads': [str(p) if (p := _choose_proxy_source(list(map(Path,x)),'d3d11.dll')) is not None else None for x in a], 'inis': [render_ini(x,working_scale=50) for x in b]}))";
    let out = Command::new(python)
        .env("HOME", home.path())
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env(
            "PYTHONPATH",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../engine"),
        )
        .args(["-c", script, &json!([archive_cases, ini_cases]).to_string()])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        actual,
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    );
}
