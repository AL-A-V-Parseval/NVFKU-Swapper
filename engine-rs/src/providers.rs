//! Release component metadata and integrity-checked artifact cache.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Component {
    pub id: String,
    pub name: String,
    pub version: String,
    pub url: String,
    pub sha256: Option<String>,
    pub size: Option<u64>,
    pub filename: String,
}

const ADDON_VERSION: &str = "v0.2.2";
const BRIDGE_VERSION: &str = "v1.4.13-pre8";
const ADDON_REPO: &str = "NapXDD/addon-dlssnr-linux";
const BRIDGE_REPO: &str = "NIGos/dlss5-bridge";

pub fn pinned() -> Vec<(&'static str, Component)> {
    [
        (
            "addon-dlssnr-linux",
            "addon-dlssnr-linux",
            "addon-dlssnr-linux",
            ADDON_VERSION,
            ADDON_REPO,
            "dlssnr-linux.addon64",
            Some(242176),
        ),
        (
            "addon-dlssnr-linux-forwarder",
            "addon-dlssnr-linux-forwarder",
            "nvngx.dll_nrfwd.dll (forwarder)",
            ADDON_VERSION,
            ADDON_REPO,
            "nvngx.dll_nrfwd.dll",
            Some(91648),
        ),
        (
            "dlss5-bridge",
            "dlss5-bridge",
            "dlss5-bridge",
            BRIDGE_VERSION,
            BRIDGE_REPO,
            "dlss5-bridge.addon64",
            Some(546304),
        ),
        (
            "dlss5-bridge-shasums",
            "dlss5-bridge",
            "dlss5-bridge SHA256SUMS",
            BRIDGE_VERSION,
            BRIDGE_REPO,
            "SHA256SUMS.txt",
            None,
        ),
    ]
    .into_iter()
    .map(|(key, id, name, version, repo, filename, size)| {
        (
            key,
            Component {
                id: id.into(),
                name: name.into(),
                version: version.into(),
                filename: filename.into(),
                url: format!("https://github.com/{repo}/releases/download/{version}/{filename}"),
                sha256: None,
                size,
            },
        )
    })
    .collect()
}

pub const ROLLING: &[(&str, &str)] = &[
    ("optiscaler", "optiscaler/OptiScaler"),
    ("dlss5-bridge", BRIDGE_REPO),
    ("addon-dlssnr-linux", ADDON_REPO),
];

pub fn catalogue() -> Vec<Value> {
    let mut rows: Vec<_> = pinned()
        .into_iter()
        .map(|(key, c)| {
            json!({
                "key": key, "name": c.name, "version": c.version, "pinned": true,
                "sha256": c.sha256, "size": c.size, "url": c.url,
            })
        })
        .collect();
    rows.extend(ROLLING.iter().map(|(key, repo)| {
        json!({
            "key": key, "name": key, "version": "(resolved at install)", "pinned": false,
            "homepage": format!("https://github.com/{repo}"),
        })
    }));
    rows
}

pub(crate) fn one_component(name: &str) -> io::Result<&str> {
    if name.is_empty() || matches!(name, "." | "..") || name.contains(['/', '\\', '\0']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid cache path component",
        ));
    }
    Ok(name)
}

impl Component {
    pub fn local_path(&self, cache: &Path) -> io::Result<PathBuf> {
        let filename = if self.filename.is_empty() {
            self.url.rsplit('/').next().unwrap_or_default()
        } else {
            &self.filename
        };
        // Python uses a comma and space between the two string fields. The
        // bundled versions/URLs are ASCII, but retain ensure_ascii for imports.
        fn quoted(text: &str) -> String {
            let json = serde_json::to_string(text).expect("strings serialize");
            let mut ascii = String::new();
            for c in json.encode_utf16() {
                if c < 0x7f {
                    ascii.push(char::from_u32(c.into()).unwrap());
                } else {
                    use std::fmt::Write as _;
                    write!(ascii, "\\u{c:04x}").unwrap();
                }
            }
            ascii
        }
        let identity = format!("[{}, {}]", quoted(&self.version), quoted(&self.url));
        let digest = format!("{:x}", Sha256::digest(identity.as_bytes()));
        Ok(cache
            .join(one_component(&self.id)?)
            .join(&digest[..24])
            .join(one_component(filename)?))
    }
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    version: String,
    url: String,
    sha256: String,
    size: u64,
}

fn receipt_path(target: &Path) -> PathBuf {
    let mut name = target.as_os_str().to_owned();
    name.push(".integrity.json");
    name.into()
}

pub(crate) fn hash_file(path: &Path) -> io::Result<(u64, String)> {
    let mut digest = Sha256::new();
    let size = io::copy(&mut File::open(path)?, &mut digest)?;
    Ok((size, format!("{:x}", digest.finalize())))
}

/// Return the verified digest to bind subsequent staging to the same bytes.
pub fn verified_digest(target: &Path, component: &Component) -> Option<String> {
    if !target.is_file() {
        return None;
    }
    let receipt = if component.sha256.is_none() {
        File::open(receipt_path(target))
            .ok()
            .and_then(|file| serde_json::from_reader::<_, Receipt>(file).ok())
            .filter(|r| {
                r.version == component.version
                    && r.url == component.url
                    && r.size > 0
                    && r.sha256.len() == 64
            })
    } else {
        None
    };
    let sha = component
        .sha256
        .as_deref()
        .or_else(|| receipt.as_ref().map(|r| r.sha256.as_str()))?;
    let (size, digest) = hash_file(target).ok()?;
    (component.size.is_none_or(|expected| size == expected)
        && receipt.as_ref().is_none_or(|r| size == r.size)
        && digest.eq_ignore_ascii_case(sha))
    .then_some(digest)
}

/// The caller supplies a transport. A verified cache hit never opens it, and
/// offline mode never touches the network. The receipt describes local bytes;
/// only an independently supplied digest can authenticate upstream content.
pub fn fetch<R: Read>(
    component: &Component,
    cache: &Path,
    offline: bool,
    transport: impl FnOnce(&str) -> io::Result<R>,
) -> io::Result<PathBuf> {
    fetch_at(component, component.local_path(cache)?, offline, transport)
}

/// A few legacy components use a flat cache path instead of versioned storage.
pub(crate) fn fetch_at<R: Read>(
    component: &Component,
    target: PathBuf,
    offline: bool,
    transport: impl FnOnce(&str) -> io::Result<R>,
) -> io::Result<PathBuf> {
    if offline {
        if verified_digest(&target, component).is_some() {
            return Ok(target);
        }
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{} is missing or invalid in cache and --skip-download was given",
                component.name
            ),
        ));
    }
    let parent = target.parent().expect("cache path has a parent");
    fs::create_dir_all(parent)?;
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(parent.join(".download.lock"))?;
    fs2::FileExt::lock_exclusive(&lock)?;
    if verified_digest(&target, component).is_some() {
        return Ok(target);
    }
    let mut response = transport(&component.url)?.take(
        component
            .size
            .map_or(u64::MAX, |size| size.saturating_add(1)),
    );
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    let mut input_digest = Sha256::new();
    let mut buffer = [0; 32 * 1024];
    let mut size = 0u64;
    loop {
        let count = match response.read(&mut buffer) {
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if count == 0 {
            break;
        }
        staged.write_all(&buffer[..count])?;
        input_digest.update(&buffer[..count]);
        size += count as u64;
    }
    if size == 0 || component.size.is_some_and(|expected| size != expected) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{}: invalid response size ({size} bytes)", component.name),
        ));
    }
    staged.as_file().sync_all()?;
    let (written, sha256) = hash_file(staged.path())?;
    if written != size
        || sha256 != format!("{:x}", input_digest.finalize())
        || component
            .sha256
            .as_ref()
            .is_some_and(|expected| !sha256.eq_ignore_ascii_case(expected))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{}: staged artifact integrity mismatch", component.name),
        ));
    }
    let record = Receipt {
        version: component.version.clone(),
        url: component.url.clone(),
        sha256,
        size,
    };
    let mut receipt = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut receipt, &record)?;
    receipt.write_all(b"\n")?;
    receipt.as_file().sync_all()?;
    staged.persist(&target)?;
    receipt.persist(receipt_path(&target))?;
    Ok(target)
}
