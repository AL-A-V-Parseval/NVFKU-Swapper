use nvfku::optiscaler::{choose_payload, render_ini, seed_ini, select_proxy, PROXY_CHOICES};
use serde_json::json;
use std::{fs, os::unix::fs::symlink, path::Path};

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
    let generated = "[DlssNr]\nEnabled=true\nWorkingScale=50\nModelStyle=0\nNrIntensity=1.0\nStructureIntensity=1.0\nGlobalIntensity=1.0\n";
    let blank = format!(
        "; written by nvfku\n; OptiScaler's own keys are left to its overlay/UI.\n{generated}"
    );
    assert_eq!(
        actual["inis"],
        json!([
            blank,
            blank,
            format!("[Inputs]\nChoice=foobar\n\n{generated}"),
            format!("{generated}Custom=2\n[App]\nKeep=1\n"),
        ])
    );
}
