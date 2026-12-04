use nvfku::{profile, providers, upstream};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs;

#[test]
fn publisher_verification_distinguishes_missing_match_and_mismatch() {
    let root = tempfile::tempdir().unwrap();
    let asset = root.path().join("test component.dll");
    fs::write(&asset, b"fixture").unwrap();
    let sum = format!("{:X}", Sha256::digest(b"fixture"));
    let entries = upstream::parse_shasums(&format!("# comment\nwrong\n{sum} *file.dll\r\nSHA256 (test component.dll) = {sum}\n{sum}  other.dll"));
    assert_eq!(entries.len(), 3);
    assert_eq!(entries["file.dll"], sum.to_ascii_lowercase());
    assert_eq!(
        upstream::verify(&asset, &entries).unwrap(),
        upstream::Verification::Verified
    );
    assert_eq!(
        upstream::verify(&root.path().join("missing"), &entries).unwrap(),
        upstream::Verification::MissingEntry
    );
    fs::write(&asset, b"changed").unwrap();
    assert!(
        matches!(upstream::verify(&asset, &entries).unwrap(), upstream::Verification::Mismatch { expected, .. } if expected == sum.to_ascii_lowercase())
    );
}

#[test]
fn sibling_preserves_release_identity_and_encodes_filename() {
    let rows = providers::pinned();
    let component = &rows
        .iter()
        .find(|(key, _)| *key == "dlss5-bridge")
        .unwrap()
        .1;
    let sibling = upstream::sibling(component, "SHA256SUMS.txt").unwrap();
    assert_eq!(
        sibling.local_path(root()).unwrap(),
        rows.iter()
            .find(|(key, _)| *key == "dlss5-bridge-shasums")
            .unwrap()
            .1
            .local_path(root())
            .unwrap()
    );
    assert!(upstream::sibling(component, "checks #1.txt")
        .unwrap()
        .url
        .ends_with("/checks%20%231.txt"));
    assert!(upstream::sibling(component, "../SHA256SUMS.txt").is_err());
}

fn root() -> &'static std::path::Path {
    std::path::Path::new("/cache")
}

#[test]
fn route_profiles_round_trip_existing_fields_and_refuse_unsafe_keys() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("profiles/42/a2.json");
    assert_eq!(
        profile::read(root.path(), "42", "a2").unwrap()["version"],
        1
    );
    assert!(!path.parent().unwrap().exists());
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        &path,
        r#"{"version": 1, "proxy_name": "winmm.dll", "future": {"preserve":true}}"#,
    )
    .unwrap();
    let mut doc = profile::read(root.path(), "42", "a2").unwrap();
    doc.insert("version".into(), json!(2));
    doc.insert("extra".into(), json!(true));
    assert_eq!(profile::write(root.path(), "42", "a2", doc).unwrap(), path);
    let doc = profile::read(root.path(), "42", "a2").unwrap();
    assert_eq!(doc["version"], 1);
    assert_eq!(doc["proxy_name"], "winmm.dll");
    assert_eq!(doc["future"]["preserve"], true);
    assert_eq!(doc["extra"], true);
    assert!(profile::write(root.path(), "../42", "a2", doc.clone()).is_err());
    assert!(profile::write(root.path(), "42", "..", doc).is_err());
    fs::write(path, b"{").unwrap();
    assert_eq!(profile::read(root.path(), "42", "a2").unwrap().len(), 1);
}
