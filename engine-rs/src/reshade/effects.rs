//! Collect required upstream effects before the game transaction starts.
use std::{
    collections::BTreeMap,
    io::{self, Cursor, Read},
    path::{Path, PathBuf},
};

const MANIFEST: &str =
    "https://raw.githubusercontent.com/crosire/reshade-shaders/list/EffectPackages.ini";
const STANDARD: &str = "https://github.com/crosire/reshade-shaders/archive/slim.zip";
const MAX_MANIFEST: u64 = 1024 * 1024;
const MAX_ARCHIVE: u64 = 32 * 1024 * 1024;
const MAX_EXPANDED: u64 = 64 * 1024 * 1024;
const MAX_MEMBERS: usize = 4096;
const MAX_PACKAGES: usize = 8;

/// Validated payloads rooted at the standard ReShade effect directory.
#[derive(Default)]
pub struct Effects(BTreeMap<PathBuf, Vec<u8>>);

impl Effects {
    pub(super) fn files(&self) -> impl Iterator<Item = (&Path, &[u8])> {
        self.0
            .iter()
            .map(|(path, bytes)| (path.as_path(), bytes.as_slice()))
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn bounded(source: impl Read, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    source.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(invalid("ReShade effect resource exceeds size limit"));
    }
    Ok(bytes)
}

fn required_urls(manifest: &str) -> Vec<&str> {
    let mut urls = Vec::new();
    let mut section = false;
    let mut required = false;
    let mut url = None;
    for line in manifest.lines().map(str::trim).chain(std::iter::once("[]")) {
        if line.starts_with('[') && line.ends_with(']') {
            if required {
                if let Some(value) = url.filter(|value| !urls.contains(value)) {
                    urls.push(value);
                }
            }
            section = true;
            required = false;
            url = None;
        } else if section && !line.starts_with(['#', ';']) {
            if let Some((key, value)) = line.split_once('=') {
                match key.trim() {
                    "Required" => required = matches!(value.trim(), "1" | "true" | "yes"),
                    "DownloadUrl" => url = Some(value.trim()).filter(|value| !value.is_empty()),
                    _ => {}
                }
            }
        }
    }
    urls
}

/// Use the publisher's required packages, with the legacy standard package
/// fallback when its manifest is unavailable or lists no required package.
/// A failed required download is not reported as a successful install.
pub fn fetch_effects<R: Read>(mut fetch: impl FnMut(&str) -> io::Result<R>) -> io::Result<Effects> {
    let manifest = fetch(MANIFEST)
        .and_then(|body| bounded(body, MAX_MANIFEST))
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok());
    let mut urls = manifest.as_deref().map(required_urls).unwrap_or_default();
    if urls.is_empty() {
        urls.push(STANDARD);
    }
    if urls.len() > MAX_PACKAGES {
        return Err(invalid("too many required ReShade effect packages"));
    }
    let mut effects = Effects::default();
    let mut total = 0;
    for url in urls {
        unpack(bounded(fetch(url)?, MAX_ARCHIVE)?, &mut effects, &mut total)?;
    }
    if !effects.0.keys().any(|p| {
        p.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("fx"))
    }) {
        return Err(invalid("required ReShade packages contain no effect files"));
    }
    Ok(effects)
}

fn unpack(bytes: Vec<u8>, effects: &mut Effects, total: &mut u64) -> io::Result<()> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(io::Error::other)?;
    if archive.len() > MAX_MEMBERS {
        return Err(invalid("too many ReShade effect archive entries"));
    }
    for index in 0..archive.len() {
        let member = archive.by_index(index).map_err(io::Error::other)?;
        let name = member.name();
        if member.enclosed_name().is_none()
            || name.contains('\\')
            || name
                .trim_end_matches('/')
                .split('/')
                .any(|p| matches!(p, "" | "." | ".."))
        {
            return Err(invalid("unsafe ReShade effect archive path"));
        }
        if member.is_dir() {
            continue;
        }
        if member
            .unix_mode()
            .is_some_and(|mode| !matches!(mode & 0o170000, 0 | 0o100000))
        {
            return Err(invalid(
                "ReShade effect archive contains a non-regular member",
            ));
        }
        let mut parts = name
            .split('/')
            .skip_while(|part| !matches!(*part, "Shaders" | "Textures"));
        let Some(tree) = parts.next() else { continue };
        let suffix: PathBuf = parts.collect();
        if suffix.as_os_str().is_empty() {
            return Err(invalid("ReShade effect tree is not a directory"));
        }
        let dest = Path::new("reshade-shaders").join(tree).join(suffix);
        if effects.0.len() >= MAX_MEMBERS || effects.0.contains_key(&dest) {
            return Err(invalid("duplicate or excessive ReShade effect paths"));
        }
        let size = member.size();
        if size > MAX_EXPANDED - *total {
            return Err(invalid("expanded ReShade effects exceed size limit"));
        }
        let data = bounded(member, size)?;
        if data.len() as u64 != size {
            return Err(invalid(
                "ReShade effect member size differs from its declaration",
            ));
        }
        *total += size;
        effects.0.insert(dest, data);
    }
    for path in effects.0.keys() {
        if path
            .ancestors()
            .skip(1)
            .any(|parent| effects.0.contains_key(parent))
        {
            return Err(invalid("ReShade effect file shadows a directory"));
        }
    }
    Ok(())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::io::Write;

    pub(in crate::reshade) fn zip(paths: &[&str]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for name in paths {
            writer
                .start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"fixture").unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn fetches_only_required_effects_and_projects_the_two_trees() {
        let manifest = b"[0]\nRequired=1\nDownloadUrl=https://example.test/required.zip\n[1]\nRequired=0\nDownloadUrl=https://example.test/optional.zip";
        let payload = zip(&["root/Shaders/A.fx", "root/Textures/B.png", "root/README.md"]);
        let files = fetch_effects(|url| {
            Ok(Cursor::new(match url {
                MANIFEST => manifest.to_vec(),
                "https://example.test/required.zip" => payload.clone(),
                _ => panic!("unexpected URL: {url}"),
            }))
        })
        .unwrap();
        assert_eq!(files.files().count(), 2);
        assert_eq!(
            files.0[Path::new("reshade-shaders/Shaders/A.fx")],
            b"fixture"
        );
    }

    #[test]
    fn rejects_traversal_cross_root_collisions_and_missing_fx() {
        for paths in [
            vec!["root/Shaders/../A.fx"],
            vec!["one/Shaders/A.fx", "two/Shaders/A.fx"],
            vec!["root/Shaders/A.fx", "root/Shaders/A.fx/B.fx"],
            vec!["root/Textures/A.png"],
        ] {
            let payload = zip(&paths);
            assert!(
                fetch_effects(|url| match url {
                    MANIFEST => Err(io::Error::other("offline manifest")),
                    STANDARD => Ok(Cursor::new(payload.clone())),
                    _ => panic!("unexpected URL"),
                })
                .is_err(),
                "{paths:?}"
            );
        }
    }
}
