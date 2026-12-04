//! Assemble Linux candidates from an already-built Flutter bundle and engine.
use crate::metadata::{self, hash, output};
use clap::ValueEnum;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    process::Command,
};

pub const NAME: &str = "nvfku-swapper";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const SOURCE: &str = "https://github.com/AL-A-V-Parseval/NVFKU-Swapper";
const DOCS: &[&str] = &[
    "README.md",
    "README.zh.md",
    "LICENSE",
    "THIRD_PARTY_NOTICES.md",
];
const GUI: &str = r##"#!/bin/sh
set -eu
case $0 in */*) DIR=${0%/*}; DIR=${DIR:-/} ;; *) DIR=. ;; esac
HERE=$(CDPATH= cd -- "$DIR" && pwd -P)
export NVFKU_ENGINE="$HERE"
exec "$HERE/app/nvfku_ui" "$@"
"##;
const CLI: &str = r##"#!/bin/sh
set -eu
case $0 in */*) DIR=${0%/*}; DIR=${DIR:-/} ;; *) DIR=. ;; esac
HERE=$(CDPATH= cd -- "$DIR" && pwd -P)
exec "$HERE/app/nvfku-engine" "$@"
"##;

#[derive(Clone, Copy, ValueEnum)]
pub enum Format {
    Tar,
    Deb,
    Appimage,
    All,
}

pub fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn regular(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.is_file() {
        Ok(())
    } else {
        Err(invalid(format!("not a regular file: {}", path.display())))
    }
}

fn copy_tree(source: &Path, target: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(source)?.is_dir() {
        return Err(invalid(format!("not a directory: {}", source.display())));
    }
    fs::create_dir(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let name = entry.file_name();
        let kind = entry.file_type()?;
        let lower = name.to_string_lossy().to_ascii_lowercase();
        if lower == "nvngx_dlssnr.dll"
            || lower == "cache"
            || lower == "__pycache__"
            || lower.ends_with(".py")
            || lower.ends_with(".pyc")
        {
            return Err(invalid(format!(
                "excluded payload entry: {}",
                entry.path().display()
            )));
        }
        if kind.is_dir() {
            copy_tree(&entry.path(), &target.join(&name))?;
        } else if kind.is_file() {
            fs::copy(entry.path(), target.join(&name))?;
        } else {
            return Err(invalid(format!(
                "unsupported payload entry: {}",
                entry.path().display()
            )));
        }
    }
    Ok(())
}

fn script(path: &Path, text: &str) -> io::Result<()> {
    fs::write(path, text)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

fn version_check(engine: &Path, pubspec: &Path) -> io::Result<()> {
    let expected = format!("nvfku {VERSION}");
    let got = output(Command::new(engine).arg("--version"))?;
    if String::from_utf8_lossy(&got).trim() != expected {
        return Err(invalid(format!(
            "expected backend {expected}; rebuild the release binary"
        )));
    }
    let yaml = fs::read_to_string(pubspec)?;
    if !yaml
        .lines()
        .any(|line| line.trim_end() == format!("version: {VERSION}"))
    {
        return Err(invalid("Flutter and engine source versions do not agree"));
    }
    Ok(())
}

struct Build<'a> {
    root: &'a Path,
    id: String,
    built: String,
    source: metadata::Provenance,
}

impl Build<'_> {
    fn stage(&self, prefix: &Path, format: &str) -> io::Result<metadata::Runtime> {
        let engine = self.root.join("engine-rs/target/release/nvfku");
        let bundle = self.root.join("app/build/linux/x64/release/bundle");
        regular(&engine)?;
        regular(&bundle.join("nvfku_ui"))?;
        fs::create_dir_all(prefix)?;
        let app = prefix.join("app");
        copy_tree(&bundle, &app)?;
        let packaged_engine = app.join("nvfku-engine");
        if packaged_engine.symlink_metadata().is_ok() {
            return Err(invalid("Flutter bundle already contains nvfku-engine"));
        }
        fs::copy(engine, &packaged_engine)?;
        version_check(&packaged_engine, &self.root.join("app/pubspec.yaml"))?;
        for name in DOCS {
            regular(&self.root.join(name))?;
            fs::copy(self.root.join(name), prefix.join(name))?;
        }
        copy_tree(&self.root.join("docs"), &prefix.join("docs"))?;
        script(&prefix.join("nvfku"), GUI)?;
        script(&prefix.join("nvfku-cli"), CLI)?;
        let list = output(Command::new(&packaged_engine).args(["--json", "model", "--list"]))?;
        let models: Value = serde_json::from_slice(&list)?;
        let builds = models["builds"]
            .as_array()
            .ok_or_else(|| invalid("invalid model catalogue"))?;
        let mut urls = builds
            .iter()
            .filter(|b| b["tested"] == true && b["downloadable"] == true)
            .filter_map(|b| b["url"].as_str());
        let url = urls
            .next()
            .ok_or_else(|| invalid("no tested downloadable model"))?;
        if urls.next().is_some() {
            return Err(invalid("multiple tested downloadable models"));
        }
        let runtime = metadata::runtime(&packaged_engine, &app)?;
        let manifest = json!({
            "name": "NVFKU-Swapper", "version": VERSION, "format": format,
            "build_id": self.id, "built": self.built, "source_provenance": self.source,
            "runtime": runtime,
            "engine_sha256": hash(&packaged_engine)?, "source": SOURCE,
            "licence": "WTFPL (this project's code only)", "model_bundled": false,
            "model": {"state": "not bundled", "how_to_get": "nvfku model --mirror-sync"},
            "model_source_url": url,
            "model_source_note": "Community mirror; see THIRD_PARTY_NOTICES.md and docs/weights.md."
        });
        let mut file = File::create(prefix.join("RELEASE.json"))?;
        serde_json::to_writer_pretty(&mut file, &manifest)?;
        writeln!(file)?;
        Ok(runtime)
    }
}

const ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="256" height="256" viewBox="0 0 256 256">
  <rect width="256" height="256" rx="56" fill="#0A0A0B"/>
  <rect x="8" y="8" width="240" height="240" rx="48" fill="none" stroke="#6CC10A" stroke-opacity=".35" stroke-width="3"/>
  <path d="M78 104h84l-24-26m40 74H94l24 26" fill="none" stroke="#6CC10A" stroke-width="16" stroke-linecap="round" stroke-linejoin="round"/>
</svg>"##;
const SUMMARY: &str = "Install DLSS 5 Neural Rendering into Linux games";

pub(crate) fn desktop_text(exec: &str) -> String {
    format!("[Desktop Entry]\nType=Application\nName=NVFKU-Swapper\nComment={SUMMARY}\nExec={exec}\nIcon={NAME}\nTerminal=false\nCategories=Utility;Settings;\nKeywords=DLSS;NVIDIA;Proton;Steam;ReShade;OptiScaler;\n")
}

pub(crate) fn icon(path: &Path) -> io::Result<()> {
    let mut svg = tempfile::NamedTempFile::new()?;
    svg.write_all(ICON.as_bytes())?;
    let bytes = output(Command::new("rsvg-convert").arg(svg.path()))?;
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(invalid("SVG renderer did not produce a PNG"));
    }
    fs::write(path, bytes)
}

fn installed_bytes(root: &Path) -> io::Result<u64> {
    let mut size = 0u64;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let meta = fs::symlink_metadata(entry.path())?;
        size += if meta.is_dir() {
            installed_bytes(&entry.path())?
        } else {
            meta.len()
        };
    }
    Ok(size)
}

fn root_tar(root: &Path, archive: &Path) -> io::Result<()> {
    output(
        Command::new("tar")
            .args([
                "--sort=name",
                "--mtime=@0",
                "--owner=0",
                "--group=0",
                "--numeric-owner",
                "-czf",
            ])
            .arg(archive)
            .arg("-C")
            .arg(root)
            .arg("."),
    )?;
    Ok(())
}

fn deb(build: &Build<'_>, stage: &Path, work: &Path, name: &str) -> io::Result<()> {
    fs::create_dir(stage)?;
    let data = stage.join("data");
    let prefix = data.join("usr/lib/nvfku");
    let runtime = build.stage(&prefix, "deb")?;
    let bin = data.join("usr/bin");
    fs::create_dir_all(&bin)?;
    script(
        &bin.join("nvfku-swapper"),
        "#!/bin/sh\nexec /usr/lib/nvfku/nvfku \"$@\"\n",
    )?;
    script(
        &bin.join("nvfku"),
        "#!/bin/sh\nexec /usr/lib/nvfku/nvfku-cli \"$@\"\n",
    )?;
    let desktop = data.join("usr/share/applications");
    fs::create_dir_all(&desktop)?;
    fs::write(desktop.join(format!("{NAME}.desktop")), desktop_text(NAME))?;
    let images = data.join("usr/share/icons/hicolor/256x256/apps");
    fs::create_dir_all(&images)?;
    icon(&images.join(format!("{NAME}.png")))?;
    let docs = data.join("usr/share/doc").join(NAME);
    fs::create_dir_all(&docs)?;
    for doc in DOCS {
        fs::copy(prefix.join(doc), docs.join(doc))?;
    }
    fs::copy(
        prefix.join("THIRD_PARTY_NOTICES.md"),
        docs.join("copyright"),
    )?;
    let control = stage.join("control");
    fs::create_dir(&control)?;
    fs::write(control.join("control"), format!(
        "Package: {NAME}\nVersion: {VERSION}\nSection: utils\nPriority: optional\nArchitecture: amd64\nDepends: {}\nInstalled-Size: {}\nMaintainer: AL-A-V-Parseval <jackyji070122@gmail.com>\nHomepage: {SOURCE}\nDescription: {SUMMARY}\n A journaled installer with ReShade and OptiScaler routes.\n The proprietary model is not included.\n",
        runtime.deb_dependencies()?, installed_bytes(&data)?.div_ceil(1024)
    ))?;
    fs::write(stage.join("debian-binary"), b"2.0\n")?;
    root_tar(&control, &stage.join("control.tar.gz"))?;
    root_tar(&data, &stage.join("data.tar.gz"))?;
    output(
        Command::new("ar")
            .current_dir(stage)
            .arg("rcD")
            .arg(work.join(name))
            .args(["debian-binary", "control.tar.gz", "data.tar.gz"]),
    )?;
    Ok(())
}

fn appimage(build: &Build<'_>, stage: &Path, work: &Path, name: &str) -> io::Result<()> {
    let dir = stage.join(format!("{NAME}.AppDir"));
    build.stage(&dir.join("usr/lib/nvfku"), "appimage")?;
    script(
        &dir.join("AppRun"),
        r##"#!/bin/sh
set -eu
case $0 in */*) DIR=${0%/*}; DIR=${DIR:-/} ;; *) DIR=. ;; esac
HERE=$(CDPATH= cd -- "$DIR" && pwd -P)
exec "$HERE/usr/lib/nvfku/nvfku" "$@"
"##,
    )?;
    fs::write(dir.join(format!("{NAME}.desktop")), desktop_text("AppRun"))?;
    let image = dir.join(format!("{NAME}.png"));
    icon(&image)?;
    fs::copy(image, dir.join(".DirIcon"))?;
    let tool = if let Some(tool) = std::env::var_os("APPIMAGETOOL") {
        tool
    } else {
        let local = std::env::var_os("HOME")
            .map(|home| Path::new(&home).join(".local/opt/appimage/appimagetool"));
        local
            .filter(|path| path.is_file())
            .map_or_else(|| "appimagetool".into(), |path| path.into_os_string())
    };
    let target = work.join(name);
    output(
        Command::new(tool)
            .env("ARCH", "x86_64")
            .env("NO_STRIP", "1")
            .arg("--no-appstream")
            .arg(dir)
            .arg(&target),
    )?;
    regular(&target)?;
    fs::set_permissions(target, fs::Permissions::from_mode(0o755))
}

pub fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

pub fn checksums(out: &Path) -> io::Result<BTreeMap<String, String>> {
    let path = out.join("SHA256SUMS");
    match fs::symlink_metadata(&path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Ok(meta) if meta.is_file() => (),
        Ok(_) => return Err(invalid("SHA256SUMS must be a regular file")),
        Err(err) => return Err(err),
    }
    let mut sums = BTreeMap::new();
    for line in fs::read_to_string(path)?.lines() {
        let (digest, name) = line
            .split_once("  ")
            .ok_or_else(|| invalid("malformed SHA256SUMS"))?;
        if digest.len() != 64
            || !digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || !safe_name(name)
        {
            return Err(invalid("malformed SHA256SUMS entry"));
        }
        if sums.insert(name.to_owned(), digest.to_owned()).is_some() {
            return Err(invalid("duplicate SHA256SUMS entry"));
        }
        let candidate = out.join(name);
        regular(&candidate)?;
        if hash(&candidate)? != digest {
            return Err(invalid(format!("artifact digest mismatch: {name}")));
        }
    }
    Ok(sums)
}

pub fn pack(root: &Path, out: &Path, format: Format) -> io::Result<()> {
    fs::create_dir_all(out)?;
    let out = out.canonicalize()?;
    let lock = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(out.join(".package.lock"))?;
    fs2::FileExt::lock_exclusive(&lock)?;
    let mut sums = checksums(&out)?;
    let stage = tempfile::tempdir()?;
    let work = tempfile::tempdir_in(&out)?;
    let suffix = work
        .path()
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.strip_prefix(".tmp"))
        .ok_or_else(|| invalid("invalid staging name"))?;
    let now = |format: &str| -> io::Result<String> {
        Ok(
            String::from_utf8(output(Command::new("date").args(["-u", format]))?)
                .map_err(io::Error::other)?
                .trim()
                .to_owned(),
        )
    };
    let build = Build {
        root,
        id: format!("{}-{suffix}", now("+%Y%m%d-%H%M%S")?),
        built: now("+%Y-%m-%dT%H:%M:%SZ")?,
        source: metadata::source(root)?,
    };
    let formats = match format {
        Format::All => vec![Format::Tar, Format::Deb, Format::Appimage],
        other => vec![other],
    };
    let mut names = Vec::new();
    for format in formats {
        let name = match format {
            Format::Tar => {
                build.stage(&stage.path().join(NAME), "tar.gz")?;
                let name = format!("{NAME}-{VERSION}-{}.tar.gz", build.id);
                output(
                    Command::new("tar")
                        .arg("-czf")
                        .arg(work.path().join(&name))
                        .arg("-C")
                        .arg(stage.path())
                        .arg(NAME),
                )?;
                name
            }
            Format::Deb => {
                let name = format!("{NAME}_{VERSION}_{}_amd64.deb", build.id);
                deb(&build, &stage.path().join("debian"), work.path(), &name)?;
                name
            }
            Format::Appimage => {
                let name = format!("{NAME}-{VERSION}-{}-x86_64.AppImage", build.id);
                appimage(&build, stage.path(), work.path(), &name)?;
                name
            }
            Format::All => unreachable!("expanded above"),
        };
        let artifact = work.path().join(&name);
        if sums.insert(name.clone(), hash(&artifact)?).is_some()
            || out.join(&name).symlink_metadata().is_ok()
        {
            return Err(invalid(format!("refusing to overwrite artifact: {name}")));
        }
        File::open(artifact)?.sync_all()?;
        names.push(name);
    }
    if metadata::source(root)? != build.source {
        return Err(invalid("source snapshot changed during packaging"));
    }
    let mut manifest = tempfile::NamedTempFile::new_in(&out)?;
    for (name, digest) in sums {
        writeln!(manifest, "{digest}  {name}")?;
    }
    manifest.as_file().sync_all()?;
    // A same-filesystem hard link publishes without clobbering a previous build.
    for name in &names {
        fs::hard_link(work.path().join(name), out.join(name))?;
    }
    manifest.persist(out.join("SHA256SUMS"))?;
    File::open(&out)?.sync_all()?;
    for name in names {
        println!("{}", out.join(name).display());
    }
    Ok(())
}
