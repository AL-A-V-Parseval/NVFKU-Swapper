//! Stage the pinned A1 component identities using the shared artifact cache.
use super::{VerifiedComponent, COMPONENTS};
use crate::{providers, upstream};
use std::{
    fs::File,
    io::{self, Cursor, Read},
    path::{Path, PathBuf},
};

const MAX_SUMS: u64 = 1024 * 1024;

pub struct AcquiredComponent {
    key: &'static str,
    path: PathBuf,
    digest: String,
    publisher_verified: bool,
}

impl AcquiredComponent {
    pub fn verified(&self) -> VerifiedComponent<'_> {
        VerifiedComponent {
            key: self.key,
            path: &self.path,
            sha256: &self.digest,
            publisher_verified: self.publisher_verified,
        }
    }
}

fn read_sums(input: impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input.take(MAX_SUMS + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_SUMS {
        return Err(io::Error::other(
            "upstream SHA256SUMS exceeds the size limit",
        ));
    }
    Ok(bytes)
}

pub fn acquire<R: Read>(
    cache: &Path,
    offline: bool,
    verify_upstream: bool,
    mut transport: impl FnMut(&str) -> io::Result<R>,
    mut note: impl FnMut(&str),
) -> io::Result<Vec<AcquiredComponent>> {
    let catalog = providers::pinned();
    let lookup = |key| {
        catalog
            .iter()
            .find(|(id, _)| *id == key)
            .map(|(_, c)| c)
            .expect("A1 catalogue entry")
    };
    let sums = if verify_upstream {
        let component = lookup("dlss5-bridge-shasums");
        let bytes = providers::fetch(component, cache, offline, |url| {
            Ok(Cursor::new(read_sums(transport(url)?)?))
        })
        .and_then(|path| {
            use sha2::{Digest, Sha256};
            let digest = providers::verified_digest(&path, component).ok_or_else(|| {
                io::Error::other("checksum list no longer matches its cache receipt")
            })?;
            let bytes = read_sums(File::open(path)?)?;
            if format!("{:x}", Sha256::digest(&bytes)) != digest {
                return Err(io::Error::other("checksum list changed while reading"));
            }
            Ok(bytes)
        });
        match bytes {
            Ok(bytes) => upstream::parse_shasums(&String::from_utf8_lossy(&bytes)),
            Err(error) => {
                note(&format!(
                    "upstream SHA256SUMS unavailable ({error}); sizes still checked"
                ));
                Default::default()
            }
        }
    } else {
        Default::default()
    };
    COMPONENTS
        .into_iter()
        .map(|(key, _)| {
            let component = lookup(key);
            let path = providers::fetch(component, cache, offline, &mut transport)?;
            let digest = providers::verified_digest(&path, component).ok_or_else(|| {
                io::Error::other(format!(
                    "{} changed after cache verification",
                    component.name
                ))
            })?;
            let expected = sums.get(&component.filename);
            if let Some(expected) =
                expected.filter(|expected| !digest.eq_ignore_ascii_case(expected))
            {
                return Err(io::Error::other(format!(
                    "upstream digest mismatch: {} (expected {expected}, got {digest})",
                    component.filename
                )));
            }
            Ok(AcquiredComponent {
                key,
                path,
                digest,
                publisher_verified: expected.is_some() || component.sha256.is_some(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn resolves_publisher_integrity_and_refuses_cached_mismatch() {
        let cache = tempfile::tempdir().unwrap();
        let catalog = providers::pinned();
        let bytes = |size| vec![17u8; size];
        let bridge = catalog
            .iter()
            .find(|(key, _)| *key == "dlss5-bridge")
            .unwrap();
        let sums = format!(
            "{:x}  {}\n",
            Sha256::digest(bytes(bridge.1.size.unwrap() as usize)),
            bridge.1.filename
        );
        let transport = |url: &str| {
            let (_, component) = catalog
                .iter()
                .find(|(_, component)| component.url == url)
                .unwrap();
            Ok(Cursor::new(
                component
                    .size
                    .map(|size| bytes(size as usize))
                    .unwrap_or_else(|| sums.clone().into_bytes()),
            ))
        };
        let acquired = acquire(cache.path(), false, true, transport, |_| {}).unwrap();
        assert_eq!(acquired.len(), 3);
        assert!(acquired[0].publisher_verified);
        assert!(!acquired[1].publisher_verified);
        let transport = |_: &str| -> io::Result<Cursor<Vec<u8>>> {
            panic!("offline acquisition called transport")
        };
        assert!(
            acquire(cache.path(), true, true, transport, |_| {}).unwrap()[0].publisher_verified
        );
        let sums_component = &catalog
            .iter()
            .find(|(key, _)| *key == "dlss5-bridge-shasums")
            .unwrap()
            .1;
        std::fs::write(
            sums_component.local_path(cache.path()).unwrap(),
            b"invalidate cache",
        )
        .unwrap();
        let mismatch = format!("{}  {}\n", "0".repeat(64), bridge.1.filename);
        let error = acquire(
            cache.path(),
            false,
            true,
            |url| {
                assert_eq!(url, sums_component.url);
                Ok(Cursor::new(mismatch.as_bytes()))
            },
            |_| {},
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains("upstream digest mismatch"));
    }
}
