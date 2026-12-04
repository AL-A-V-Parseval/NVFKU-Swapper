use clap::{Args, ValueEnum};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::error::Error;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    System,
    Dark,
    Light,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    System,
    En,
    Zh,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum YesNo {
    Yes,
    No,
}

#[derive(Debug, Default, Args)]
pub struct Patch {
    #[arg(long = "python")]
    python_path: Option<String>,
    #[arg(long)]
    steam_root: Option<String>,
    #[arg(long)]
    download_cache: Option<String>,
    #[arg(long = "proxy")]
    proxy_mode: Option<String>,
    #[arg(long, value_enum)]
    verify_upstream: Option<YesNo>,
    #[arg(long, value_enum)]
    theme: Option<Theme>,
    #[arg(long, value_enum)]
    language: Option<Language>,
}

impl Patch {
    fn is_empty(&self) -> bool {
        self.python_path.is_none()
            && self.steam_root.is_none()
            && self.download_cache.is_none()
            && self.proxy_mode.is_none()
            && self.verify_upstream.is_none()
            && self.theme.is_none()
            && self.language.is_none()
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default)]
struct Settings {
    version: u32,
    // Retain this field in the version-1 on-disk format; Rust does not use it.
    python_path: String,
    steam_root: String,
    download_cache: String,
    proxy_mode: String,
    verify_upstream: bool,
    route_preference: BTreeMap<String, String>,
    theme: Theme,
    language: Language,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: 1,
            python_path: String::new(),
            steam_root: String::new(),
            download_cache: String::new(),
            proxy_mode: "auto".to_owned(),
            verify_upstream: true,
            route_preference: BTreeMap::new(),
            theme: Theme::System,
            language: Language::System,
        }
    }
}

impl Settings {
    fn load(path: &Path) -> Result<(Self, bool), Box<dyn Error>> {
        let raw = match fs::read(path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((Self::default(), false)),
            Err(e) => return Err(e.into()),
        };
        let value: serde_json::Value = serde_json::from_slice(&raw)?;
        if value.get("version").and_then(serde_json::Value::as_u64) != Some(1) {
            return Err("unsupported settings schema; expected version 1".into());
        }
        Ok((serde_json::from_value(value)?, true))
    }

    fn apply(&mut self, patch: Patch) {
        if let Some(value) = patch.python_path {
            self.python_path = value;
        }
        if let Some(value) = patch.steam_root {
            self.steam_root = value;
        }
        if let Some(value) = patch.download_cache {
            self.download_cache = value;
        }
        if let Some(value) = patch.proxy_mode {
            self.proxy_mode = value;
        }
        if let Some(value) = patch.verify_upstream {
            self.verify_upstream = matches!(value, YesNo::Yes);
        }
        if let Some(value) = patch.theme {
            self.theme = value;
        }
        if let Some(value) = patch.language {
            self.language = value;
        }
    }
}

#[derive(Serialize)]
pub struct Snapshot {
    settings: Settings,
    file: PathBuf,
    stored: bool,
    #[serde(skip)]
    changed: bool,
}

impl Snapshot {
    pub fn display(&self) {
        let settings = &self.settings;
        fn label<'a>(value: &'a str, default: &'a str) -> &'a str {
            if value.is_empty() {
                default
            } else {
                value
            }
        }
        println!("settings ({})", self.file.display());
        for (key, value) in [
            (
                "python",
                label(&settings.python_path, "(project venv, else python3)"),
            ),
            ("steam root", label(&settings.steam_root, "(discovered)")),
            (
                "download cache",
                label(&settings.download_cache, "(state directory)"),
            ),
            ("network", &settings.proxy_mode),
            (
                "verify upstream digests",
                if settings.verify_upstream {
                    "yes"
                } else {
                    "no"
                },
            ),
        ] {
            println!("  {key:<24} {value}");
        }
        if self.changed {
            println!("  (saved)");
        }
    }
}

pub fn steam_root(state: &Path) -> Result<String, Box<dyn Error>> {
    Ok(Settings::load(&state.join("settings.json"))?.0.steam_root)
}

pub fn run(state: &Path, patch: Patch) -> Result<Snapshot, Box<dyn Error>> {
    fs::create_dir_all(state)?;
    let file = state.join("settings.json");
    let changed = !patch.is_empty();
    let (settings, stored) = if changed {
        // The old engine uses flock on the same stable inode. Hold it across
        // read, merge, and rename, including when old and new writers coexist.
        let lock = OpenOptions::new()
            .create(true)
            .append(true)
            .open(state.join("settings.lock"))?;
        FileExt::lock_exclusive(&lock)?;
        let (mut settings, _) = Settings::load(&file)?;
        settings.apply(patch);
        let mut temporary = NamedTempFile::new_in(state)?;
        serde_json::to_writer_pretty(&mut temporary, &settings)?;
        temporary.write_all(b"\n")?;
        temporary.persist(&file)?;
        (settings, true)
    } else {
        Settings::load(&file)?
    };
    Ok(Snapshot {
        settings,
        file,
        stored,
        changed,
    })
}
