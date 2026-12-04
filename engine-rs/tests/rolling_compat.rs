use nvfku::rolling::{LookupError, Resolver};
use serde_json::{json, Value};
use std::{fs, process::Command};

const REPO: &str = "https://github.com/optiscaler/OptiScaler";

fn release(tag: &str, date: &str, prerelease: bool, source: &str) -> Value {
    json!({"tag_name":tag,"published_at":date,"prerelease":prerelease,"assets":[
        {"name":"bundle.7z","browser_download_url":format!("{source}/releases/download/{tag}/bundle.7z"),"size":42}
    ]})
}

#[test]
fn stable_selection_preference_cache_and_stale_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let mut resolver = Resolver::new(dir.path());
    let releases = json!([
        release("beta", "2026-05-04", true, REPO),
        release("old", "2026-05-01", false, REPO),
        release("foreign", "2026-05-05", false, "https://example.test"),
        release("stable", "2026-05-03", false, REPO),
    ]);
    let queried = |url: &str| {
        assert_eq!(
            url,
            "https://api.github.com/repos/optiscaler/OptiScaler/releases?per_page=15"
        );
        Ok(releases.clone())
    };
    assert_eq!(
        resolver
            .resolve("optiscaler", None, 1000.0, queried)
            .unwrap()
            .version,
        "stable"
    );
    assert_eq!(
        resolver
            .resolve("optiscaler", Some(true), 1000.0, queried)
            .unwrap()
            .version,
        "beta"
    );
    let forbidden = |_: &str| panic!("unexpected API query");
    assert_eq!(
        resolver
            .resolve("optiscaler", None, 1899.0, forbidden)
            .unwrap()
            .version,
        "stable"
    );
    assert_eq!(
        resolver
            .resolve("optiscaler", None, 1900.0, |_| Err(LookupError::Status(
                503
            )))
            .unwrap()
            .version,
        "stable"
    );
    let cache: Value =
        serde_json::from_slice(&fs::read(dir.path().join("rolling.json")).unwrap()).unwrap();
    assert_eq!(cache["optiscaler:None"]["at"], 1000.0);
    assert_eq!(cache["optiscaler:True"]["component"]["name"], "bundle.7z");
}

#[test]
fn rate_limit_survives_stale_fallback_and_suppresses_later_queries() {
    let dir = tempfile::tempdir().unwrap();
    let mut resolver = Resolver::new(dir.path());
    resolver
        .resolve("optiscaler", None, 1000.0, |_| {
            Ok(json!([release("stable", "2026-05-03", false, REPO)]))
        })
        .unwrap();
    let stale = resolver
        .resolve("optiscaler", None, 1900.0, |_| {
            Err(LookupError::Status(429))
        })
        .unwrap();
    assert_eq!(stale.version, "stable");
    let forbidden = |_: &str| panic!("unexpected API query");
    assert_eq!(
        resolver
            .resolve("dlss5-bridge", None, 1901.0, forbidden)
            .unwrap()
            .version,
        "v1.4.13-pre8"
    );
    let mut later = Resolver::new(dir.path());
    assert_eq!(
        later
            .resolve("addon-dlssnr-linux", None, 3699.0, forbidden)
            .unwrap()
            .version,
        "v0.2.2"
    );
    let cache: Value =
        serde_json::from_slice(&fs::read(dir.path().join("rolling.json")).unwrap()).unwrap();
    assert_eq!(cache["_rate_limited_until"], 3700.0);
    assert_eq!(cache["optiscaler:None"]["component"]["version"], "stable");
}

#[test]
fn cli_reads_python_rolling_cache_without_network() {
    let home = tempfile::tempdir().unwrap();
    let state = home.path().join("state");
    fs::create_dir_all(state.join("cache")).unwrap();
    let doc = json!({
        "_rate_limited_until": 4_102_444_800u64,
        "optiscaler:None": {"at": 1, "component": {
            "id":"optiscaler", "name":"cache.7z", "version":"cached-v1", "filename":"cache.7z",
            "url":format!("{REPO}/releases/download/cached-v1/cache.7z"), "size": 123, "license":"GPL-3.0"
        }}
    });
    fs::write(state.join("cache/rolling.json"), doc.to_string()).unwrap();
    let args = [
        "--json",
        "--state-dir",
        state.to_str().unwrap(),
        "providers",
        "--resolve",
    ];
    let rust = Command::new(env!("CARGO_BIN_EXE_nvfku"))
        .env("HOME", home.path())
        .args(args)
        .output()
        .unwrap();
    assert!(
        rust.status.success(),
        "{}",
        String::from_utf8_lossy(&rust.stderr)
    );
    let rows: Value = serde_json::from_slice(&rust.stdout).unwrap();
    assert_eq!(rows[4]["version"], "cached-v1");
    assert_eq!(rows[4]["size"], 123);
    assert_eq!(rows[5]["version"], "v1.4.13-pre8");
    assert_eq!(rows[6]["version"], "v0.2.2");
    if let Some(python) = std::env::var_os("NVFKU_TEST_REFERENCE_PYTHON") {
        // Reset the shared cache so both commands start from the same document.
        fs::write(state.join("cache/rolling.json"), doc.to_string()).unwrap();
        let reference = Command::new(python)
            .env("HOME", home.path())
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env(
                "PYTHONPATH",
                concat!(env!("CARGO_MANIFEST_DIR"), "/../engine"),
            )
            .args(["-m", "nvfku"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            reference.status.success(),
            "{}",
            String::from_utf8_lossy(&reference.stderr)
        );
        assert_eq!(
            rows,
            serde_json::from_slice::<Value>(&reference.stdout).unwrap()
        );
    }
}
