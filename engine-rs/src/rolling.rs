//! GitHub release selection and the shared Python/Rust rolling metadata cache.
use crate::providers::{Component, ROLLING};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const TTL: f64 = 900.0;
const RATE_LIMIT_BACKOFF: f64 = 1800.0;

#[derive(Debug)]
pub enum LookupError {
    Status(u16),
    Other(String),
}

impl std::fmt::Display for LookupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Status(code) => write!(f, "GitHub API returned HTTP {code}"),
            Self::Other(message) => f.write_str(message),
        }
    }
}
impl std::error::Error for LookupError {}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    prerelease: bool,
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    size: Option<u64>,
}

fn asset_matches(key: &str, name: &str) -> bool {
    !(name.is_empty() || name.contains(['/', '\\', '\0']))
        && match key {
            "optiscaler" => name.ends_with(".7z"),
            "dlss5-bridge" => name.ends_with("dlss5-bridge.addon64"),
            "addon-dlssnr-linux" => name.ends_with("dlssnr-linux.addon64"),
            _ => false,
        }
}

fn valid_component(key: &str, repo: &str, c: &Component) -> bool {
    let prefix = format!("/{repo}/releases/download/");
    c.id == key
        && !c.version.is_empty()
        && asset_matches(key, &c.filename)
        && reqwest::Url::parse(&c.url).is_ok_and(|url| {
            url.scheme() == "https"
                && url.host_str() == Some("github.com")
                && url.port().is_none()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && url
                    .path()
                    .get(..prefix.len())
                    .is_some_and(|part| part.eq_ignore_ascii_case(&prefix))
                && url.path()[prefix.len()..].split('/').count() == 2
        })
}

fn select(
    key: &str,
    repo: &str,
    preference: Option<bool>,
    payload: Value,
) -> Result<Component, LookupError> {
    if payload.is_object() {
        return Err(LookupError::Other(format!(
            "GitHub API error for {key}: {}",
            payload["message"].as_str().unwrap_or("unknown response")
        )));
    }
    let releases: Vec<Release> = serde_json::from_value(payload).map_err(|err| {
        LookupError::Other(format!("invalid GitHub release response for {key}: {err}"))
    })?;
    let mut ordered: Vec<_> = releases
        .iter()
        .filter(|r| !r.assets.is_empty() && preference.is_none_or(|prefer| prefer == r.prerelease))
        .collect();
    ordered.sort_by(|a, b| {
        a.prerelease
            .cmp(&b.prerelease)
            .then_with(|| b.published_at.cmp(&a.published_at))
    });
    if ordered.is_empty() {
        return Err(LookupError::Other(format!("no usable release for {key}")));
    }
    for release in ordered.into_iter().chain(&releases) {
        for asset in &release.assets {
            let c = Component {
                id: key.into(),
                name: asset.name.clone(),
                version: release.tag_name.clone(),
                url: asset.browser_download_url.clone(),
                sha256: None,
                size: asset.size,
                filename: asset.name.clone(),
            };
            if valid_component(key, repo, &c) {
                return Ok(c);
            }
        }
    }
    Err(LookupError::Other(format!(
        "no matching asset in {key} releases"
    )))
}

fn seed(key: &str, repo: &str) -> Component {
    let (name, version, size) = match key {
        "optiscaler" => (
            "Optiscaler_0.9.4-final.20260718._MM.7z",
            "v0.9.4",
            55_016_448,
        ),
        "dlss5-bridge" => ("dlss5-bridge.addon64", "v1.4.13-pre8", 546_304),
        _ => ("dlssnr-linux.addon64", "v0.2.2", 242_176),
    };
    Component {
        id: key.into(),
        name: name.into(),
        version: version.into(),
        url: format!("https://github.com/{repo}/releases/download/{version}/{name}"),
        sha256: None,
        size: Some(size),
        filename: name.into(),
    }
}

fn read_cache(path: &Path) -> Map<String, Value> {
    fs::File::open(path)
        .ok()
        .and_then(|file| serde_json::from_reader(file).ok())
        .unwrap_or_default()
}

fn update(path: &Path, patch: Map<String, Value>) -> io::Result<()> {
    let parent = path.parent().expect("rolling.json has a parent");
    fs::create_dir_all(parent)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(parent.join(".rolling.lock"))?;
    fs2::FileExt::lock_exclusive(&lock)?;
    let mut doc = read_cache(path);
    for (key, value) in patch {
        let clock = |v: &Value| {
            if key == "_rate_limited_until" {
                v.as_f64()
            } else {
                v["at"].as_f64()
            }
        };
        if doc
            .get(&key)
            .is_none_or(|existing| clock(existing) <= clock(&value))
        {
            doc.insert(key, value);
        }
    }
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut staged, &doc)?;
    staged.persist(path)?;
    Ok(())
}

fn cache_slot(key: &str, preference: Option<bool>) -> String {
    let label = match preference {
        None => "None",
        Some(true) => "True",
        Some(false) => "False",
    };
    format!("{key}:{label}")
}

fn cached_release(
    cache: &Map<String, Value>,
    key: &str,
    repo: &str,
    preference: Option<bool>,
) -> Option<(f64, Component)> {
    let row = cache.get(&cache_slot(key, preference))?;
    let component = serde_json::from_value::<Component>(row.get("component")?.clone()).ok()?;
    valid_component(key, repo, &component)
        .then_some((row["at"].as_f64().unwrap_or_default(), component))
}

pub struct Resolver {
    cache_path: PathBuf,
    rate_limited: bool,
}

impl Resolver {
    pub fn new(cache: &Path) -> Self {
        Self {
            cache_path: cache.join("rolling.json"),
            rate_limited: false,
        }
    }

    /// Look up cached release metadata or its bundled seed without contacting GitHub or rewriting metadata.
    pub fn cached(&self, key: &str, preference: Option<bool>) -> Result<Component, LookupError> {
        let (_, repo) = ROLLING
            .iter()
            .find(|(id, _)| *id == key)
            .ok_or_else(|| LookupError::Other(format!("unknown component {key}")))?;
        Ok(
            cached_release(&read_cache(&self.cache_path), key, repo, preference)
                .map_or_else(|| seed(key, repo), |(_, component)| component),
        )
    }

    pub fn resolve(
        &mut self,
        key: &str,
        preference: Option<bool>,
        now: f64,
        query: impl FnOnce(&str) -> Result<Value, LookupError>,
    ) -> Result<Component, LookupError> {
        let (_, repo) = ROLLING
            .iter()
            .find(|(id, _)| *id == key)
            .ok_or_else(|| LookupError::Other(format!("unknown component {key}")))?;
        let slot = cache_slot(key, preference);
        let cache = read_cache(&self.cache_path);
        let cached = cached_release(&cache, key, repo, preference);
        if let Some((_, component)) = cached.as_ref().filter(|(at, _)| now - at < TTL) {
            return Ok(component.clone());
        }
        let mut patch = Map::new();
        let resolved = if self.rate_limited
            || cache
                .get("_rate_limited_until")
                .and_then(Value::as_f64)
                .unwrap_or_default()
                > now
        {
            None
        } else {
            let url = format!("https://api.github.com/repos/{repo}/releases?per_page=15");
            match query(&url).and_then(|response| select(key, repo, preference, response)) {
                Ok(c) => Some(c),
                Err(error) => {
                    if matches!(error, LookupError::Status(403 | 429)) {
                        self.rate_limited = true;
                        patch.insert(
                            "_rate_limited_until".into(),
                            json!(now + RATE_LIMIT_BACKOFF),
                        );
                    }
                    None
                }
            }
        };
        if let (None, Some((_, cached))) = (&resolved, cached) {
            if !patch.is_empty() {
                let _ = update(&self.cache_path, patch);
            }
            return Ok(cached);
        }
        let component = resolved.unwrap_or_else(|| seed(key, repo));
        patch.insert(slot, json!({"at": now, "component": component}));
        // As in the reference, failure to save optional resolution metadata does not block use.
        let _ = update(&self.cache_path, patch);
        Ok(component)
    }
}
