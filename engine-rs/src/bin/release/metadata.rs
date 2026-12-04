//! Source and ELF identity shared by the packager and verifier.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::Command,
};

pub fn output(command: &mut Command) -> io::Result<Vec<u8>> {
    let result = command.output()?;
    if !result.status.success() {
        return Err(io::Error::other(format!(
            "{command:?} failed ({}): {}",
            result.status,
            String::from_utf8_lossy(&result.stderr).trim()
        )));
    }
    Ok(result.stdout)
}

pub fn hash(path: &Path) -> io::Result<String> {
    let mut reader = File::open(path)?;
    let mut sha = Sha256::new();
    io::copy(&mut reader, &mut sha)?;
    Ok(format!("{:x}", sha.finalize()))
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Provenance {
    pub revision: String,
    pub dirty: bool,
    pub tree_sha256: String,
}

pub fn source(root: &Path) -> io::Result<Provenance> {
    let git = |args: &[&str]| output(Command::new("git").current_dir(root).args(args));
    let revision = String::from_utf8(git(&["rev-parse", "HEAD"])?).map_err(io::Error::other)?;
    let dirty = !git(&["status", "--porcelain", "--untracked-files=all"])?.is_empty();
    let listing = git(&[
        "ls-files",
        "-z",
        "--cached",
        "--others",
        "--exclude-standard",
    ])?;
    let names: BTreeSet<_> = listing
        .split(|b| *b == 0)
        .filter(|name| !name.is_empty())
        .collect();
    let mut digest = Sha256::new();
    for name in names {
        let path = root.join(OsStr::from_bytes(name));
        digest.update(name);
        digest.update([0]);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_symlink() => {
                digest.update(b"symlink:");
                digest.update(fs::read_link(&path)?.as_os_str().as_bytes());
            }
            Ok(meta) if meta.is_file() => digest.update(hash(&path)?),
            Ok(_) => digest.update(b"absent"),
            Err(err) if err.kind() == io::ErrorKind::NotFound => digest.update(b"absent"),
            Err(err) => return Err(err),
        }
        digest.update([0]);
    }
    Ok(Provenance {
        revision: revision.trim().into(),
        dirty,
        tree_sha256: format!("{:x}", digest.finalize()),
    })
}

fn tuple(version: &str) -> Option<Vec<u32>> {
    version.split('.').map(|part| part.parse().ok()).collect()
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Runtime {
    pub backend: String,
    pub architecture: String,
    pub glibc_min: String,
    pub glibcxx_min: Option<String>,
    pub cxxabi_min: Option<String>,
}

pub fn runtime(engine: &Path, bundle: &Path) -> io::Result<Runtime> {
    let mut result = Runtime {
        backend: "rust".into(),
        architecture: "x86_64".into(),
        glibc_min: "2.34".into(),
        glibcxx_min: None,
        cxxabi_min: None,
    };
    let mut paths = vec![engine.to_owned(), bundle.join("nvfku_ui")];
    for entry in fs::read_dir(bundle.join("lib"))? {
        let path = entry?.path();
        if path.extension() == Some(OsStr::new("so")) {
            paths.push(path);
        }
    }
    for path in paths {
        let mut magic = [0; 4];
        File::open(&path)?.read_exact(&mut magic)?;
        if &magic != b"\x7fELF" {
            return Err(io::Error::other(format!(
                "not an ELF file: {}",
                path.display()
            )));
        }
        let bytes = output(
            Command::new("readelf")
                .env("LC_ALL", "C")
                .arg("--version-info")
                .arg(&path),
        )?;
        let versions = String::from_utf8(bytes).map_err(io::Error::other)?;
        result.observe(&versions);
    }
    Ok(result)
}

impl Runtime {
    fn observe(&mut self, symbols: &str) {
        let mut glibc = Some(std::mem::take(&mut self.glibc_min));
        for word in symbols.split_whitespace() {
            for (prefix, current) in [
                ("GLIBC_", &mut glibc),
                ("GLIBCXX_", &mut self.glibcxx_min),
                ("CXXABI_", &mut self.cxxabi_min),
            ] {
                if let Some(tag) = word.strip_prefix(prefix) {
                    if let Some(version) = tuple(tag) {
                        if current
                            .as_deref()
                            .and_then(tuple)
                            .is_none_or(|old| version > old)
                        {
                            *current = Some(tag.into());
                        }
                    }
                }
            }
        }
        self.glibc_min = glibc.expect("declared libc floor");
    }

    pub fn deb_dependencies(&self) -> io::Result<String> {
        // GNU libstdc++ ABI history; unknown numeric versions fail closed.
        const GLIBCXX: &[&str] = &[
            "4.1.1", "4.1.1", "4.1.1", "4.1.1", "4.1.1", "4.1.1", "4.1.1", "4.1.1", "4.1.1",
            "4.2.0", "4.3.0", "4.4.0", "4.4.1", "4.4.2", "4.5.0", "4.6.0", "4.6.1", "4.7.0",
            "4.8.0", "4.8.3", "4.9.0", "5.1.0", "6.1.0", "7.1.0", "7.2.0", "8.1.0", "9.1.0",
            "9.2.0", "9.3.0", "11.1.0", "12.1.0", "13.1.0", "13.2.0", "14.1.0", "15.1.0",
        ];
        const CXXABI: &[&str] = &[
            "4.1.1", "4.1.1", "4.3.0", "4.4.0", "4.5.0", "4.6.0", "4.7.0", "4.8.0", "4.9.0",
            "5.1.0", "6.1.0", "7.1.0", "9.1.0", "11.1.0", "13.1.0", "14.1.0", "15.1.0", "16.1.0",
        ];
        fn release(
            tag: Option<&str>,
            family: &str,
            base: &[u32],
            releases: &[&'static str],
        ) -> io::Result<&'static str> {
            let Some(tag) = tag else {
                return Ok("4.1.1");
            };
            let parts = tuple(tag).unwrap_or_default();
            let index = match parts.strip_prefix(base) {
                Some([]) => Some(0),
                Some([i]) => Some(*i as usize),
                _ => None,
            };
            index
                .and_then(|i| releases.get(i).copied())
                .ok_or_else(|| io::Error::other(format!("unknown {family} requirement: {tag}")))
        }
        let a = release(self.glibcxx_min.as_deref(), "GLIBCXX", &[3, 4], GLIBCXX)?;
        let b = release(self.cxxabi_min.as_deref(), "CXXABI", &[1, 3], CXXABI)?;
        let cxx = if tuple(a) >= tuple(b) { a } else { b };
        Ok(format!("libc6 (>= {}), libstdc++6 (>= {cxx}), libgtk-3-0, libblkid1, libepoxy0, libglib2.0-0, libgcc-s1", self.glibc_min))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floors_are_numeric_and_unknown_abis_fail_closed() {
        let mut runtime = Runtime {
            backend: "rust".into(),
            architecture: "x86_64".into(),
            glibc_min: "2.34".into(),
            glibcxx_min: None,
            cxxabi_min: None,
        };
        runtime.observe("Name: GLIBC_2.9 Name: GLIBC_2.39 Name: GLIBCXX_3.4.9 Name: CXXABI_1.3.14");
        assert!(runtime
            .deb_dependencies()
            .unwrap()
            .starts_with("libc6 (>= 2.39), libstdc++6 (>= 13.1.0), "));
        runtime.observe("Name: GLIBCXX_3.4.999");
        assert!(runtime
            .deb_dependencies()
            .unwrap_err()
            .to_string()
            .contains("unknown GLIBCXX"));
    }
}
