//! Publisher checksum lists. An absent entry and a mismatch are different outcomes.
use crate::providers::{hash_file, one_component, Component};
use reqwest::Url;
use std::{collections::BTreeMap, io, path::Path};

pub fn sibling(component: &Component, name: &str) -> io::Result<Component> {
    one_component(name)?;
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "invalid release asset URL");
    let mut url = Url::parse(&component.url).map_err(|_| invalid())?;
    if url.scheme() != "https"
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path().ends_with('/')
    {
        return Err(invalid());
    }
    url.set_query(None);
    url.set_fragment(None);
    url.path_segments_mut()
        .map_err(|_| invalid())?
        .pop()
        .push(name);
    Ok(Component {
        id: component.id.clone(),
        name: name.into(),
        version: component.version.clone(),
        url: url.into(),
        sha256: None,
        size: None,
        filename: name.into(),
    })
}

fn digest(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|c| c.is_ascii_hexdigit())
}

pub fn parse_shasums(text: &str) -> BTreeMap<String, String> {
    let mut entries = BTreeMap::new();
    for line in text
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
    {
        if let Some(sum) = line.get(..64).filter(|sum| digest(sum)) {
            let name = line[64..].trim_start();
            let name = name.strip_prefix('*').unwrap_or(name).trim();
            if !name.is_empty() {
                entries.insert(name.into(), sum.to_ascii_lowercase());
            }
        } else if let Some((name, sum)) = line
            .strip_prefix("SHA256")
            .map(str::trim_start)
            .and_then(|rest| rest.strip_prefix('('))
            .and_then(|rest| rest.rsplit_once(')'))
        {
            if let Some(sum) = sum
                .trim_start()
                .strip_prefix('=')
                .map(str::trim)
                .filter(|sum| digest(sum))
            {
                let name = name.trim();
                if !name.is_empty() {
                    entries.insert(name.into(), sum.to_ascii_lowercase());
                }
            }
        }
    }
    entries
}

#[derive(Debug, PartialEq, Eq)]
pub enum Verification {
    MissingEntry,
    Verified,
    Mismatch { actual: String, expected: String },
}

pub fn verify(path: &Path, entries: &BTreeMap<String, String>) -> io::Result<Verification> {
    let Some(expected) = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| entries.get(name))
    else {
        return Ok(Verification::MissingEntry);
    };
    let (_, actual) = hash_file(path)?;
    Ok(if actual.eq_ignore_ascii_case(expected) {
        Verification::Verified
    } else {
        Verification::Mismatch {
            actual,
            expected: expected.clone(),
        }
    })
}
