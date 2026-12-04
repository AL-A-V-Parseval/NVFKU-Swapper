//! Extract vetted regular files into a private staging directory. Archive paths
//! are validated before decoding; metadata is never applied to the filesystem.
use sevenz_rust2::{ArchiveReader, Password};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
};

const INPUT_LIMIT: u64 = 256 * 1024 * 1024;
const OUTPUT_LIMIT: u64 = 512 * 1024 * 1024;
const ENTRY_LIMIT: usize = 4096;
const MEMORY_LIMIT_KIB: usize = 128 * 1024;

pub struct StagedArchive {
    _dir: tempfile::TempDir,
    pub files: Vec<PathBuf>,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn safe_name(name: &str, directory: bool) -> io::Result<&str> {
    let trimmed = if directory {
        name.strip_suffix('/').unwrap_or(name)
    } else {
        name
    };
    if trimmed.len() > 4096
        || trimmed.split('/').count() > 32
        || trimmed.contains(['\\', ':'])
        || trimmed.chars().any(char::is_control)
        || trimmed.split('/').any(|part| {
            part.is_empty()
                || part.len() > 255
                || matches!(part, "." | "..")
                || part.ends_with(['.', ' '])
        })
    {
        return Err(invalid("unsafe 7z member path"));
    }
    Ok(trimmed)
}

fn validate(entries: &[sevenz_rust2::ArchiveEntry]) -> io::Result<()> {
    if entries.len() > ENTRY_LIMIT {
        return Err(invalid("too many 7z members"));
    }
    let mut paths = BTreeMap::new();
    let mut total = 0u64;
    for entry in entries {
        let name = safe_name(&entry.name, entry.is_directory)?.to_lowercase();
        let attrs = entry.windows_attributes;
        let unix_type = (attrs >> 16) & 0o170000;
        let expected = if entry.is_directory {
            0o040000
        } else {
            0o100000
        };
        if entry.is_anti_item
            || attrs & 0x400 != 0
            || (unix_type != 0 && unix_type != expected)
            || (entry.is_directory && (entry.size != 0 || entry.has_stream))
            || (!entry.has_stream && entry.size != 0)
        {
            return Err(invalid("unsupported 7z member type"));
        }
        if paths.insert(name, entry.is_directory).is_some() {
            return Err(invalid("duplicate 7z member path"));
        }
        total = total
            .checked_add(entry.size)
            .filter(|total| *total <= OUTPUT_LIMIT)
            .ok_or_else(|| invalid("7z members exceed expanded size limit"))?;
    }
    for name in paths.keys() {
        let mut ancestor = name.as_str();
        while let Some((parent, _)) = ancestor.rsplit_once('/') {
            if paths.get(parent) == Some(&false) {
                return Err(invalid("7z member has a regular file as parent"));
            }
            ancestor = parent;
        }
    }
    Ok(())
}

pub fn extract_7z(archive: &Path) -> io::Result<StagedArchive> {
    if !archive.symlink_metadata()?.is_file() {
        return Err(invalid("7z archive must be a regular file"));
    }
    let source = File::open(archive)?;
    if source.metadata()?.len() > INPUT_LIMIT {
        return Err(invalid("7z archive exceeds input size limit"));
    }
    let mut reader =
        ArchiveReader::new_with_memory_limit(source, Password::empty(), MEMORY_LIMIT_KIB)
            .map_err(|error| invalid(format!("cannot read 7z archive: {error}")))?;
    reader.set_thread_count(1);
    validate(&reader.archive().files)?;
    let expected_files = reader
        .archive()
        .files
        .iter()
        .filter(|entry| !entry.is_directory)
        .count();
    let dir = tempfile::tempdir()?;
    let mut files = Vec::new();
    reader
        .for_each_entries_with_decision_allowing_surplus(|entry, source| {
            if !entry.is_directory {
                let target = dir.path().join(safe_name(&entry.name, false)?);
                fs::create_dir_all(target.parent().expect("staged member has a parent"))?;
                let mut file = File::create_new(&target)?;
                if io::copy(&mut source.take(entry.size + 1), &mut file)? != entry.size {
                    return Err(invalid("7z member length does not match header").into());
                }
                files.push(target);
            }
            Ok(sevenz_rust2::EntryDecision::Continue)
        })
        .map_err(|error| invalid(format!("cannot extract 7z archive: {error}")))?;
    if files.len() != expected_files {
        return Err(invalid("incomplete 7z extraction"));
    }
    Ok(StagedArchive { _dir: dir, files })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
    use std::io::Cursor;

    fn fixture(path: &Path, names: &[&str]) {
        let mut writer = ArchiveWriter::new(Cursor::new(Vec::new())).unwrap();
        for name in names {
            writer
                .push_archive_entry(ArchiveEntry::new_file(name), Some(name.as_bytes()))
                .unwrap();
        }
        fs::write(path, writer.finish().unwrap().into_inner()).unwrap();
    }

    #[test]
    fn extracts_nested_regular_files_into_owned_staging() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("fixture.7z");
        fixture(&path, &["dx12/OptiScaler.dll", "OptiScaler.ini"]);
        let staged = extract_7z(&path).unwrap();
        assert_eq!(staged.files.len(), 2);
        assert_eq!(fs::read(&staged.files[0]).unwrap(), b"dx12/OptiScaler.dll");
        assert_eq!(fs::read(&staged.files[1]).unwrap(), b"OptiScaler.ini");
        let path = staged.files[0].clone();
        drop(staged);
        assert!(!path.exists());
    }

    #[test]
    fn optiscaler_selects_payload_and_seed_from_staged_archive() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("optiscaler.7z");
        fixture(
            &path,
            &[
                "dxgi.dll",
                "DX11/OptiScaler.dll",
                "DX12/OptiScaler.dll",
                "OptiScaler.ini",
                "",
            ],
        );
        assert!(extract_7z(&path).is_err());
        fixture(
            &path,
            &[
                "dxgi.dll",
                "DX11/OptiScaler.dll",
                "DX12/OptiScaler.dll",
                "OptiScaler.ini",
            ],
        );
        let staged = extract_7z(&path).unwrap();
        let payload = crate::optiscaler::choose_payload(&staged.files, "dxgi.dll").unwrap();
        let ini = crate::optiscaler::seed_ini(&staged.files).unwrap();
        assert_eq!(fs::read(payload).unwrap(), b"DX12/OptiScaler.dll");
        assert_eq!(fs::read(ini).unwrap(), b"OptiScaler.ini");
    }

    #[test]
    fn rejects_traversal_collisions_and_special_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("fixture.7z");
        for names in [
            &["../outside"][..],
            &["/outside"],
            &["C:/outside"],
            &["folder\\outside"],
            &["A.dll", "a.dll"],
            &["A", "a/child"],
        ] {
            fixture(&path, names);
            assert!(extract_7z(&path).is_err(), "{names:?}");
        }
        let mut entry = ArchiveEntry::new_file("link");
        entry.windows_attributes = 0o120777 << 16;
        assert!(validate(&[entry]).is_err());
        let mut entry = ArchiveEntry::new_file("huge");
        entry.has_stream = true;
        entry.size = OUTPUT_LIMIT + 1;
        assert!(validate(&[entry]).is_err());
    }
}
