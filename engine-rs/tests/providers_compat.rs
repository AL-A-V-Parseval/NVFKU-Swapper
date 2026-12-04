use nvfku::providers::{fetch, Component};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{fs, io, path::Path, process::Command};

fn fixture() -> Component {
    Component {
        id: "test-component".into(),
        name: "Test component".into(),
        version: "v1".into(),
        url: "https://example.test/plugin.dll".into(),
        sha256: None,
        size: Some(3),
        filename: "plugin.dll".into(),
    }
}

#[test]
fn offline_hits_require_receipt_or_publisher_digest_and_never_call_transport() {
    let root = tempfile::tempdir().unwrap();
    let cache = root.path().join("cache");
    let mut component = fixture();
    let forbidden = |_: &str| -> io::Result<&[u8]> { panic!("unexpected transport") };
    assert!(fetch(&component, &cache, true, forbidden).is_err());
    assert!(!cache.exists());
    let path = fetch(&component, &cache, false, |_| Ok(&b"abc"[..])).unwrap();
    assert_eq!(fetch(&component, &cache, true, forbidden).unwrap(), path);
    assert_eq!(fetch(&component, &cache, false, forbidden).unwrap(), path);
    fs::write(&path, b"xyz").unwrap();
    assert!(fetch(&component, &cache, true, forbidden).is_err());
    let receipt = path.with_file_name("plugin.dll.integrity.json");
    fs::remove_file(receipt).unwrap();
    assert!(fetch(&component, &cache, true, forbidden).is_err());
    component.sha256 = Some(format!("{:X}", Sha256::digest(b"xyz")));
    assert_eq!(fetch(&component, &cache, true, forbidden).unwrap(), path);
}

#[test]
fn failed_transport_size_or_digest_does_not_replace_cached_bytes() {
    let cache = tempfile::tempdir().unwrap();
    let mut component = fixture();
    let path = fetch(&component, cache.path(), false, |_| Ok(&b"abc"[..])).unwrap();
    component.sha256 = Some(format!("{:x}", Sha256::digest(b"xyz")));
    for response in [&b""[..], &b"extra"[..], &b"bad"[..]] {
        assert!(fetch(&component, cache.path(), false, |_| Ok(response)).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"abc");
    }
    assert!(
        fetch::<&[u8]>(&component, cache.path(), false, |_| Err(io::Error::other(
            "transport failed"
        )))
        .is_err()
    );
    assert_eq!(fs::read(&path).unwrap(), b"abc");
    assert_eq!(
        fetch(&component, cache.path(), false, |_| Ok(&b"xyz"[..])).unwrap(),
        path
    );
    assert_eq!(fs::read(path).unwrap(), b"xyz");
}

#[test]
fn catalogue_and_cache_keys_match_reference_when_configured() {
    let home = tempfile::tempdir().unwrap();
    let run = |command: &mut Command| {
        let out = command
            .env("HOME", home.path())
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let rust = run(Command::new(env!("CARGO_BIN_EXE_nvfku")).args(["--json", "providers"]));
    assert_eq!(rust.as_array().unwrap().len(), 7);
    let Some(python) = std::env::var_os("NVFKU_TEST_REFERENCE_PYTHON") else {
        return;
    };
    let engine = Path::new(env!("CARGO_MANIFEST_DIR")).join("../engine");
    let reference = run(Command::new(&python).env("PYTHONPATH", engine).args([
        "-m",
        "nvfku",
        "--json",
        "providers",
    ]));
    assert_eq!(rust, reference);
    let names = run(Command::new(python).args(["-c", "import json,hashlib,sys; print(json.dumps([hashlib.sha256(json.dumps([s, sys.argv[1]]).encode()).hexdigest()[:24] for s in ['v1', 'vα😀\\x7f']]))", &fixture().url]));
    for (index, version) in ["v1", "vα😀\u{7f}"].into_iter().enumerate() {
        let mut component = fixture();
        component.version = version.into();
        let path = component.local_path(Path::new("/cache")).unwrap();
        assert_eq!(
            path.parent().unwrap().file_name().unwrap().to_str(),
            names[index].as_str()
        );
    }
}
