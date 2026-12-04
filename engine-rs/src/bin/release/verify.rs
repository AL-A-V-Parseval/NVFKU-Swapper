//! Verify trusted local build candidates. AppImage extraction and smoke checks
//! execute packaged code; this is not a sandbox for third-party downloads.
use crate::{
    metadata::{self, hash, output},
    package::{self, invalid, Format, VERSION},
};
use flate2::read::GzDecoder;
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::{self, Read},
    os::unix::fs::PermissionsExt,
    path::{Component, Path},
    process::Command,
};

#[derive(Deserialize)]
struct Manifest {
    version: String,
    format: String,
    build_id: String,
    model_bundled: bool,
    #[serde(flatten)]
    identity: Identity,
}

#[derive(Deserialize, PartialEq, Eq)]
struct Identity {
    source_provenance: metadata::Provenance,
    runtime: metadata::Runtime,
    engine_sha256: String,
}

fn require(ok: bool, message: impl FnOnce() -> String) -> io::Result<()> {
    if ok {
        Ok(())
    } else {
        Err(invalid(message()))
    }
}

fn extract(source: impl Read, root: &Path) -> io::Result<()> {
    let mut archive = tar::Archive::new(GzDecoder::new(source));
    let mut seen = HashSet::new();
    let mut total = 0u64;
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?;
        let mut relative = std::path::PathBuf::new();
        for component in path.components() {
            match component {
                Component::Normal(name) => relative.push(name),
                Component::CurDir => (),
                _ => return Err(invalid(format!("unsafe archive path: {}", path.display()))),
            }
        }
        let kind = entry.header().entry_type();
        if relative.as_os_str().is_empty() && kind.is_dir() {
            continue;
        }
        if !seen.insert(relative.clone())
            || seen.len() > 20_000
            || !(kind.is_dir() || kind.is_file())
        {
            return Err(invalid(format!(
                "duplicate, unsafe or excessive archive entry: {}",
                path.display()
            )));
        }
        let target = root.join(relative);
        if kind.is_dir() {
            fs::create_dir_all(&target)?;
        } else {
            let size = entry.size();
            total = total
                .checked_add(size)
                .filter(|size| *size <= 1024 * 1024 * 1024)
                .ok_or_else(|| invalid("expanded archive exceeds 1 GiB"))?;
            fs::create_dir_all(target.parent().expect("private root"))?;
            let mut file = File::create_new(&target)?;
            if io::copy(&mut entry, &mut file)? != size {
                return Err(invalid("truncated archive member"));
            }
            file.set_permissions(fs::Permissions::from_mode(entry.header().mode()? & 0o777))?;
        }
    }
    Ok(())
}

fn field(path: &Path, name: &str) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    require(
        meta.is_file() && meta.permissions().mode() & 0o111 != 0,
        || format!("not executable: {name}"),
    )
}

fn check_tree(root: &Path) -> io::Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        require(
            !matches!(name.as_str(), "nvngx_dlssnr.dll" | "__pycache__" | "cache")
                && !name.ends_with(".py")
                && !name.ends_with(".pyc"),
            || format!("excluded file: {}", entry.path().display()),
        )?;
        if kind.is_dir() {
            check_tree(&entry.path())?;
        } else {
            require(kind.is_file(), || {
                format!("unexpected entry: {}", entry.path().display())
            })?;
        }
    }
    Ok(())
}

fn smoke(root: &Path) -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let command = |args: &[&str], expected: i32| -> io::Result<Vec<u8>> {
        let home = home.path();
        let got = Command::new("/usr/bin/timeout")
            .arg("30s")
            .arg(root.join("nvfku-cli"))
            .arg("--state-dir")
            .arg(home.join("state"))
            .args(args)
            .env_clear()
            .env("PATH", home.join("bin"))
            .env("HOME", home)
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_CACHE_HOME", home.join("cache"))
            .current_dir(home)
            .output()?;
        require(got.status.code() == Some(expected), || {
            format!(
                "CLI smoke {args:?}: {}: {}",
                got.status,
                String::from_utf8_lossy(&got.stderr)
            )
        })?;
        Ok(got.stdout)
    };
    require(
        String::from_utf8_lossy(&command(&["--version"], 0)?).trim() == format!("nvfku {VERSION}"),
        || "unexpected CLI version".into(),
    )?;
    let settings: Value = serde_json::from_slice(&command(&["--json", "settings"], 0)?)?;
    let backups: Value = serde_json::from_slice(&command(&["--json", "backups"], 0)?)?;
    let rollback: Value = serde_json::from_slice(&command(
        &["--json", "rollback", "missing-acceptance-journal"],
        1,
    )?)?;
    require(
        settings.is_object() && backups == serde_json::json!([]) && rollback["ok"] == false,
        || "unexpected CLI smoke JSON".into(),
    )
}

fn payload(prefix: &Path, format: &str, digest: &str) -> io::Result<Manifest> {
    require(fs::symlink_metadata(prefix)?.is_dir(), || {
        "payload is not a directory".into()
    })?;
    check_tree(prefix)?;
    for name in ["app/nvfku_ui", "app/nvfku-engine", "nvfku", "nvfku-cli"] {
        field(&prefix.join(name), name)?;
    }
    for name in ["LICENSE", "THIRD_PARTY_NOTICES.md"] {
        require(prefix.join(name).is_file(), || format!("missing {name}"))?;
    }
    let manifest: Manifest = serde_json::from_reader(File::open(prefix.join("RELEASE.json"))?)?;
    let source = &manifest.identity.source_provenance;
    let hex = |s: &str, length| {
        s.len() == length
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    require(
        manifest.format == format
            && manifest.version == VERSION
            && !manifest.model_bundled
            && package::safe_name(&manifest.build_id)
            && (hex(&source.revision, 40) || hex(&source.revision, 64))
            && hex(&source.tree_sha256, 64),
        || "invalid release manifest".into(),
    )?;
    let app = prefix.join("app");
    let engine = app.join("nvfku-engine");
    require(
        manifest.identity.engine_sha256 == digest && hash(&engine)? == digest,
        || "backend digest differs from release build or manifest".into(),
    )?;
    require(
        metadata::runtime(&engine, &app)? == manifest.identity.runtime,
        || "measured runtime differs from release manifest".into(),
    )?;
    let mut binaries = vec![engine, app.join("nvfku_ui")];
    for entry in fs::read_dir(app.join("lib"))? {
        let binary = entry?.path();
        if binary.extension().is_some_and(|x| x == "so") {
            binaries.push(binary);
        }
    }
    for binary in binaries {
        let links = output(Command::new("ldd").arg(&binary))?;
        require(
            !String::from_utf8_lossy(&links).contains("not found"),
            || format!("unresolved dependency: {}", binary.display()),
        )?;
    }
    smoke(prefix)?;
    Ok(manifest)
}

pub fn verify(out: &Path, source: &Path, required: &[Format]) -> io::Result<()> {
    let artifacts = package::checksums(out)?;
    require(!artifacts.is_empty(), || {
        "empty or missing SHA256SUMS".into()
    })?;
    let digest = hash(&source.join("engine-rs/target/release/nvfku"))?;
    let mut formats = HashSet::new();
    let mut identities = BTreeMap::new();
    for name in artifacts.keys() {
        let artifact = out.join(name).canonicalize()?;
        let temporary = tempfile::tempdir()?;
        let root = temporary.path();
        let (prefix, format) = if name.ends_with(".tar.gz") {
            extract(File::open(artifact)?, root)?;
            (root.join(package::NAME), "tar.gz")
        } else if name.ends_with(".deb") {
            let table = output(Command::new("ar").arg("t").arg(&artifact))?;
            require(
                table == b"debian-binary\ncontrol.tar.gz\ndata.tar.gz\n",
                || "invalid Debian ar members".into(),
            )?;
            let member = |name| output(Command::new("ar").arg("p").arg(&artifact).arg(name));
            require(member("debian-binary")? == b"2.0\n", || {
                "invalid Debian version marker".into()
            })?;
            let control = root.join("control");
            let data = root.join("data");
            fs::create_dir(&control)?;
            fs::create_dir(&data)?;
            extract(member("control.tar.gz")?.as_slice(), &control)?;
            extract(member("data.tar.gz")?.as_slice(), &data)?;
            output(
                Command::new("desktop-file-validate")
                    .arg(data.join("usr/share/applications/nvfku-swapper.desktop")),
            )?;
            (data.join("usr/lib/nvfku"), "deb")
        } else if name.ends_with(".AppImage") {
            output(
                Command::new("/usr/bin/timeout")
                    .arg("60s")
                    .arg(&artifact)
                    .arg("--appimage-extract")
                    .current_dir(root),
            )?;
            let appdir = root.join("squashfs-root");
            field(&appdir.join("AppRun"), "AppRun")?;
            output(
                Command::new("desktop-file-validate").arg(appdir.join("nvfku-swapper.desktop")),
            )?;
            (appdir.join("usr/lib/nvfku"), "appimage")
        } else {
            return Err(invalid(format!("unsupported artifact: {name}")));
        };
        let manifest = payload(&prefix, format, &digest)?;
        if format == "deb" {
            let control = fs::read_to_string(root.join("control/control"))?;
            let expected = format!("Depends: {}", manifest.identity.runtime.deb_dependencies()?);
            require(control.lines().any(|line| line == expected), || {
                "unexpected Debian dependencies".into()
            })?;
        }
        if let Some(previous) = identities.get(&manifest.build_id) {
            require(previous == &manifest.identity, || {
                "inconsistent package identity for the same build".into()
            })?;
        } else {
            identities.insert(manifest.build_id, manifest.identity);
        }
        formats.insert(format);
        println!("{name}: checksum, payload, runtime and isolated CLI PASS");
    }
    for format in required {
        let ok = match format {
            Format::Tar => formats.contains("tar.gz"),
            Format::Deb => formats.contains("deb"),
            Format::Appimage => formats.contains("appimage"),
            Format::All => formats.len() == 3,
        };
        require(ok, || "required package format missing".into())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::GzEncoder, Compression};

    #[test]
    fn archive_accepts_regular_file_and_rejects_links_and_traversal() {
        for (name, kind, allowed) in [
            ("safe/file", tar::EntryType::Regular, true),
            ("../escape", tar::EntryType::Regular, false),
            ("safe/link", tar::EntryType::Symlink, false),
        ] {
            let mut archive = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
            let mut header = tar::Header::new_gnu();
            header.as_gnu_mut().unwrap().name[..name.len()].copy_from_slice(name.as_bytes());
            header.set_size(0);
            header.set_mode(0o755);
            header.set_entry_type(kind);
            if kind.is_symlink() {
                header.set_link_name("/tmp").unwrap();
            }
            header.set_cksum();
            archive.append(&header, io::empty()).unwrap();
            let bytes = archive.into_inner().unwrap().finish().unwrap();
            let root = tempfile::tempdir().unwrap();
            assert_eq!(
                extract(bytes.as_slice(), root.path()).is_ok(),
                allowed,
                "{name}"
            );
        }
    }
}
