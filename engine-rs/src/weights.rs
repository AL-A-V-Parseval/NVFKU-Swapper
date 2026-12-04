//! Pinned model catalogue and verified, staged archive handling.
use crate::{model, providers::hash_file, transport::Http};
use serde::Serialize;
use std::{
    fs::{self, File},
    io::{self, Read, Seek},
    path::{Path, PathBuf},
};

const ARCHIVE: &str = "nvngx_dlssnr_310.8.0.zip";
const URL: &str =
    "https://github.com/RankFTW/rhi-repo/releases/download/dlssnr-310.8.0/nvngx_dlssnr_310.8.0.zip";
const ARCHIVE_LIMIT: u64 = 256 * 1024 * 1024;

#[derive(Clone, Copy, Serialize)]
pub struct Build {
    pub label: &'static str,
    pub version: &'static str,
    pub sha256: &'static str,
    pub size: u64,
    pub tested: bool,
    pub vendor: &'static str,
    pub source: &'static str,
    pub note: &'static str,
    pub downloadable: bool,
    pub url: Option<&'static str>,
    pub vendor_signed: Option<bool>,
}

pub const BUILDS: &[Build] = &[
    Build {
        label: "DLSS NR 310.8.0 — RTX 50",
        version: "310.8.0",
        sha256: model::TESTED_SHA256,
        size: model::TESTED_SIZE,
        tested: true,
        vendor: "nvidia",
        source: "NVIDIA-signed runtime, redistributed by RankFTW/rhi-repo",
        note: "the build addon-dlssnr-linux v0.2.2 was measured against",
        downloadable: true,
        url: Some(URL),
        vendor_signed: Some(true),
    },
    Build {
        label: "DLSS NR 310.8 — ShortFuse cross-generation",
        version: "310.8",
        sha256: "e67dee209320cdafe0e93e45675d7aa34323a53acc57a72b2e40a181581c989a",
        size: 0,
        tested: false,
        vendor: "community",
        source: "ShortFuse rebuild, referenced by wilsjo2/OptiScaler-DLSSNR-PreSR-Multipass",
        note: "for RTX 20/30/40; not the build the add-on was measured against",
        downloadable: false,
        url: None,
        vendor_signed: None,
    },
    Build {
        label: "NVNGX DLSSNR (Magpie-Experimental)",
        version: "unknown",
        sha256: "984bee0f775c277d5829b8fd6775d53a7b0f75396c852b3aaf06a18375f81014",
        size: model::TESTED_SIZE,
        tested: false,
        vendor: "nvidia",
        source: "DLSS5-Tools/Magpie-Experimental on this machine",
        note: "same size as the tested build, different digest",
        downloadable: false,
        url: None,
        vendor_signed: None,
    },
    Build {
        label: "NVNGX DLSSNR (shipped in games)",
        version: "unknown",
        sha256: "8270b350cd82de5ce89806872cdd6b6a9249b80836b91bbeb3573470744cc206",
        size: model::TESTED_SIZE,
        tested: false,
        vendor: "nvidia",
        source: "bundled by DLSS5-Swapper 2.2.7 and shipped by Cyberpunk 2077, MSFS2024",
        note: "same size as the tested build, different digest",
        downloadable: false,
        url: None,
        vendor_signed: None,
    },
];

#[derive(Serialize)]
pub struct Inspection<'a> {
    pub path: &'a Path,
    pub size: u64,
    pub sha256: String,
    pub known: bool,
    pub tested: bool,
    pub label: Option<&'static str>,
    pub source: Option<&'static str>,
    pub note: Option<&'static str>,
}

pub fn inspect(path: &Path) -> io::Result<Inspection<'_>> {
    let (size, sha256) = hash_file(path)?;
    let build = BUILDS.iter().find(|b| b.sha256 == sha256);
    Ok(Inspection {
        path,
        size,
        sha256,
        known: build.is_some(),
        tested: build.is_some_and(|b| b.tested),
        label: build.map(|b| b.label),
        source: build.map(|b| b.source),
        note: build.map(|b| b.note),
    })
}

fn verify(path: &Path, size: u64, digest: &str) -> bool {
    fs::metadata(path).is_ok_and(|stat| stat.is_file() && stat.len() == size)
        && hash_file(path)
            .is_ok_and(|(actual_size, actual)| actual_size == size && actual == digest)
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn zip_error(error: zip::result::ZipError) -> io::Error {
    use zip::result::ZipError;
    match error {
        ZipError::Io(error) if error.kind() != io::ErrorKind::UnexpectedEof => error,
        other => io::Error::new(io::ErrorKind::InvalidData, other),
    }
}

// zip 4 indexes entries by name, so exact duplicates can disappear from its
// public iteration. Verify that the indexed headers cover the directory.
fn check_directory<R: Read + Seek>(
    archive: &mut R,
    mut offset: u64,
    headers: &[u64],
) -> io::Result<()> {
    use io::SeekFrom;
    for &header in headers {
        if header != offset {
            return Err(invalid("duplicate or inconsistent ZIP directory entries"));
        }
        archive.seek(SeekFrom::Start(offset))?;
        let mut fixed = [0; 46];
        archive.read_exact(&mut fixed)?;
        if &fixed[..4] != b"PK\x01\x02" {
            return Err(invalid("invalid ZIP central directory header"));
        }
        let variable = [28, 30, 32]
            .into_iter()
            .map(|i| u64::from(u16::from_le_bytes([fixed[i], fixed[i + 1]])))
            .sum::<u64>();
        offset = offset
            .checked_add(46 + variable)
            .ok_or_else(|| invalid("invalid ZIP central directory offset"))?;
    }
    archive.seek(SeekFrom::Start(offset))?;
    let mut signature = [0; 4];
    archive.read_exact(&mut signature)?;
    if !matches!(&signature, b"PK\x05\x06" | b"PK\x06\x06") {
        return Err(invalid(
            "unexpected records after ZIP central directory entries",
        ));
    }
    Ok(())
}

fn extract<R: Read + Seek>(
    archive: R,
    target: &Path,
    size: u64,
    digest: &str,
) -> io::Result<tempfile::NamedTempFile> {
    let mut archive = archive;
    let mut zip = zip::ZipArchive::new(&mut archive).map_err(zip_error)?;
    let start = zip.central_directory_start();
    let mut headers = Vec::with_capacity(zip.len());
    let mut found = None;
    for index in 0..zip.len() {
        let member = zip.by_index_raw(index).map_err(zip_error)?;
        headers.push(member.central_header_start());
        if member.is_dir()
            || !member
                .name()
                .rsplit('/')
                .next()
                .is_some_and(|name| name.eq_ignore_ascii_case(model::NAME))
        {
            continue;
        }
        if member.is_symlink() || member.size() != size || found.replace(index).is_some() {
            return Err(invalid("ambiguous or invalid model archive member"));
        }
    }
    let index = found.ok_or_else(|| invalid("archive does not contain the pinned model member"))?;
    check_directory(zip.into_inner(), start, &headers)?;
    let mut zip = zip::ZipArchive::new(archive).map_err(zip_error)?;
    let member = zip.by_index(index).map_err(zip_error)?;
    let mut staged =
        tempfile::NamedTempFile::new_in(target.parent().expect("model path has parent"))?;
    if io::copy(&mut member.take(size.saturating_add(1)), &mut staged)? != size
        || !verify(staged.path(), size, digest)
    {
        return Err(invalid(
            "the downloaded model does not match the pinned size and SHA-256",
        ));
    }
    staged.as_file().sync_all()?;
    Ok(staged)
}

pub fn download(cache: &Path) -> io::Result<PathBuf> {
    obtain(cache, &BUILDS[0], || {
        Http::new().map_err(io::Error::other)?.artifact(URL)
    })
}

/// Copy the pinned model from the cache without changing the cached file.
pub fn place(
    state: &Path,
    game: &crate::steam::Game,
) -> Result<PathBuf, crate::journal::InstallError> {
    place_verified(state, game, &BUILDS[0], || download(&state.join("cache")))
}

fn place_verified(
    state: &Path,
    game: &crate::steam::Game,
    build: &Build,
    obtain: impl FnOnce() -> io::Result<PathBuf>,
) -> Result<PathBuf, crate::journal::InstallError> {
    use crate::{anticheat, journal, transaction::GameLock};
    let begin = journal::InstallError::Begin;
    let root = game.install_dir.canonicalize().map_err(begin)?;
    let exe = match &game.launch_exe {
        Some(exe) => {
            let relative = exe
                .strip_prefix(&game.install_dir)
                .map_err(|_| begin(invalid("executable is outside the game directory")))?;
            if relative.as_os_str().is_empty() {
                return Err(begin(invalid("invalid game executable path")));
            }
            Some(root.join(relative))
        }
        None => None,
    };
    let dir = exe.as_deref().and_then(Path::parent).unwrap_or(&root);
    let check_exe = || {
        if let Some(exe) = &exe {
            if !fs::symlink_metadata(exe)?.is_file() {
                return Err(invalid("expected a regular game executable"));
            }
        }
        Ok(())
    };
    let sources: Vec<_> = exe.iter().map(PathBuf::as_path).collect();
    let check_safety = || {
        if !anticheat::detect(game).permits_install() {
            return Err(invalid("anti-cheat detected or inspection incomplete"));
        }
        check_exe()
    };
    let target = dir.join(model::NAME);
    let already_present = || {
        fs::symlink_metadata(&target).is_ok_and(|meta| meta.is_file())
            && verify(&target, build.size, build.sha256)
    };
    {
        let lock = GameLock::for_install(state, &root).map_err(begin)?;
        lock.preflight_files(&sources, &[&target]).map_err(begin)?;
        check_safety().map_err(begin)?;
        if already_present() {
            return Ok(target);
        }
    }
    let cached = obtain().map_err(begin)?;
    let mut staged = tempfile::NamedTempFile::new().map_err(begin)?;
    io::copy(
        &mut File::open(cached)
            .map_err(begin)?
            .take(build.size.saturating_add(1)),
        &mut staged,
    )
    .map_err(begin)?;
    if !verify(staged.path(), build.size, build.sha256) {
        return Err(begin(invalid(
            "cached model does not match the pinned size and SHA-256",
        )));
    }
    journal::install(
        state,
        &root,
        &format!("steam-{}", game.appid),
        "model",
        None,
        |writer| {
            writer.preflight_files(&sources, &[&target])?;
            check_safety()?;
            if !already_present() {
                writer.replace(&target, staged.reopen()?, "NVIDIA model", false)?;
            }
            Ok(())
        },
    )?;
    Ok(target)
}

fn obtain<R: Read>(
    cache: &Path,
    build: &Build,
    transport: impl FnOnce() -> io::Result<R>,
) -> io::Result<PathBuf> {
    let cache = cache.join("weights");
    let target = cache.join(&build.sha256[..16]).join(model::NAME);
    let archive_path = cache.join(ARCHIVE);
    fs::create_dir_all(target.parent().expect("model path has parent"))?;
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(cache.join(".weights.lock"))?;
    fs2::FileExt::lock_exclusive(&lock)?;
    if verify(&target, build.size, build.sha256) {
        return Ok(target);
    }
    if archive_path.is_file() {
        let file = File::open(&archive_path)?;
        let result = if file.metadata()?.len() > ARCHIVE_LIMIT {
            Err(invalid("model archive exceeds size limit"))
        } else {
            extract(file, &target, build.size, build.sha256)
        };
        match result {
            Ok(staged) => {
                staged.persist(&target)?;
                return Ok(target);
            }
            Err(err) if err.kind() == io::ErrorKind::InvalidData => {
                fs::remove_file(&archive_path)?;
                return Err(io::Error::new(
                    err.kind(),
                    format!("{err}; invalid cached archive removed"),
                ));
            }
            Err(err) => return Err(err),
        }
    }
    let mut archive = tempfile::NamedTempFile::new_in(&cache)?;
    let bytes = io::copy(&mut transport()?.take(ARCHIVE_LIMIT + 1), &mut archive)?;
    if bytes == 0 || bytes > ARCHIVE_LIMIT {
        return Err(invalid("invalid model archive download size"));
    }
    archive.as_file().sync_all()?;
    let staged = extract(archive.reopen()?, &target, build.size, build.sha256)?;
    archive.persist(archive_path)?;
    staged.persist(&target)?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;

    #[test]
    fn model_placement_verifies_cache_preserves_symlink_target_and_rolls_back() {
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("state");
        let root = temp.path().join("game");
        let dir = root.join("bin");
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("Game.exe");
        fs::write(&exe, b"synthetic executable").unwrap();
        let cached = temp.path().join("cached");
        let external = temp.path().join("original");
        let target = dir.join(model::NAME);
        fs::write(&external, b"original").unwrap();
        std::os::unix::fs::symlink(&external, &target).unwrap();
        let build = Build {
            size: 3,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ..BUILDS[0]
        };
        let game = crate::steam::Game {
            appid: "123".into(),
            install_dir: root.clone(),
            launch_exe: Some(exe),
            ..Default::default()
        };
        fs::write(&cached, b"xyz").unwrap();
        let place = || place_verified(&state, &game, &build, || Ok(cached.clone()));
        assert!(place()
            .unwrap_err()
            .to_string()
            .contains("pinned size and SHA-256"));
        assert_eq!(fs::read_link(&target).unwrap(), external);
        fs::write(&cached, b"abc").unwrap();
        assert_eq!(place().unwrap(), target);
        assert_eq!(fs::read(&target).unwrap(), b"abc");
        assert_eq!(fs::read(&cached).unwrap(), b"abc");
        assert_eq!(fs::read(&external).unwrap(), b"original");
        place_verified(&state, &game, &build, || panic!("already present")).unwrap();
        let entries = serde_json::to_value(crate::journal::list(&state, None).unwrap()).unwrap();
        assert_eq!(entries.as_array().unwrap().len(), 1);
        crate::journal::rollback(&state, entries[0]["id"].as_str().unwrap(), None).unwrap();
        assert_eq!(fs::read_link(&target).unwrap(), external);
        fs::write(root.join("BattlEye.ini"), []).unwrap();
        assert!(
            place_verified(&state, &game, &build, || panic!("blocked before download"))
                .unwrap_err()
                .to_string()
                .contains("anti-cheat")
        );
    }

    fn archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, content) in entries {
            writer
                .start_file(
                    *name,
                    SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Deflated),
                )
                .unwrap();
            writer.write_all(content).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn authenticates_inner_bytes_and_rejects_duplicate_members() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join(model::NAME);
        let digest = format!("{:x}", Sha256::digest(b"abc"));
        let valid = archive(&[("nested/nvngx_dlssnr.dll", b"abc")]);
        let staged = extract(Cursor::new(valid), &target, 3, &digest).unwrap();
        assert_eq!(fs::read(staged.path()).unwrap(), b"abc");
        assert!(!target.exists());
        let wrong = archive(&[(model::NAME, b"xyz")]);
        assert!(extract(Cursor::new(wrong), &target, 3, &digest).is_err());
        let two = archive(&[(model::NAME, b"abc"), ("other/nvngx_dlssnr.dll", b"abc")]);
        assert!(extract(Cursor::new(two), &target, 3, &digest).is_err());
        // The writer forbids exact duplicates; rename the other member in the
        // already constructed fixture to exercise the reader's duplicate case.
        let other = b"xvngx_dlssnr.dll";
        let mut duplicate = archive(&[
            (model::NAME, b"abc"),
            (std::str::from_utf8(other).unwrap(), b"abc"),
        ]);
        let positions: Vec<_> = duplicate
            .windows(other.len())
            .enumerate()
            .filter_map(|(i, bytes)| (bytes == other).then_some(i))
            .collect();
        assert_eq!(positions.len(), 2);
        for offset in positions {
            duplicate[offset] = b'n';
        }
        assert!(extract(Cursor::new(duplicate), &target, 3, &digest).is_err());
    }

    #[test]
    fn publishes_verified_download_and_can_reuse_both_cache_layers() {
        let root = tempfile::tempdir().unwrap();
        let build = Build {
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            size: 3,
            ..BUILDS[0]
        };
        let bytes = archive(&[(model::NAME, b"abc")]);
        let path = obtain(root.path(), &build, || Ok(bytes.as_slice())).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"abc");
        assert_eq!(
            fs::read(root.path().join("weights").join(ARCHIVE)).unwrap(),
            bytes
        );
        let no_network = || -> io::Result<&[u8]> { panic!("unexpected network request") };
        assert_eq!(obtain(root.path(), &build, no_network).unwrap(), path);
        fs::write(&path, b"xyz").unwrap();
        assert_eq!(obtain(root.path(), &build, no_network).unwrap(), path);
        assert_eq!(fs::read(&path).unwrap(), b"abc");
    }

    #[test]
    fn rejects_corrupt_archive_without_replacing_cached_model() {
        let root = tempfile::tempdir().unwrap();
        let cache = root.path().join("weights");
        let build = &BUILDS[0];
        let target = cache.join(&build.sha256[..16]).join(model::NAME);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, b"existing").unwrap();
        let cached = cache.join(ARCHIVE);
        fs::write(&cached, b"not an archive").unwrap();
        assert!(obtain::<&[u8]>(root.path(), build, || panic!(
            "cached archive should be tried first"
        ))
        .is_err());
        assert!(!cached.exists());
        assert_eq!(fs::read(&target).unwrap(), b"existing");
        assert!(obtain(root.path(), build, || Ok(&b"invalid download"[..])).is_err());
        assert!(!cached.exists());
        assert_eq!(fs::read(&target).unwrap(), b"existing");
    }
}
