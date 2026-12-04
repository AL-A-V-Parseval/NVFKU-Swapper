//! Read-only discovery of Steam libraries and game installation evidence.
use crate::{pe, vdf};
use serde::{Deserialize, Serialize};
pub(crate) mod scan_cache;
use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

const EXCLUDED: &[&str] = &[
    "unins",
    "setup",
    "installer",
    "crashpad",
    "crashreport",
    "launcher_update",
    "vcredist",
    "dxsetup",
    "dotnet",
    "redist",
    "helper",
    "touchhelper",
    "updater",
    "eac",
    "battleye",
    "be_service",
    "easyanticheat",
    "anticheat",
    "activation",
    "editor",
    "dedicated",
    "unrealcefsubprocess",
    "epicwebhelper",
    "prerequisites",
    "dxwebsetup",
    "ue4prereq",
];
const PRUNED: &[&str] = &[
    "content",
    "paks",
    "movies",
    "audio",
    "sound",
    "textures",
    "shaders",
    "cache",
    "saved",
    "config",
    "localization",
    "assetregistry",
    "derivedatacache",
    "__pycache__",
    ".git",
    "mods",
    "plugins",
];
const BACKUPS: &[&str] = &["_dlss5_backup", "originals", ".nvfku", "reshade-shaders"];

pub(crate) fn is_backup_path(path: &Path, root: &Path) -> bool {
    path.strip_prefix(root)
        .ok()
        .and_then(Path::parent)
        .is_some_and(|parent| {
            parent.components().any(|part| {
                BACKUPS.contains(&part.as_os_str().to_string_lossy().to_lowercase().as_str())
            })
        })
}
const RESHADE: &[&str] = &[
    "dxgi.dll",
    "d3d11.dll",
    "d3d12.dll",
    "dinput8.dll",
    "opengl32.dll",
    "version.dll",
];
const DIRECT: &[(&str, &[&str])] = &[
    (
        "DirectX 12",
        &["d3d12.dll", "d3d12core.dll", "D3D12CreateDevice"],
    ),
    ("DirectX 11", &["d3d11.dll", "D3D11CreateDevice"]),
    ("DirectX 10", &["d3d10.dll", "d3d10_1.dll", "d3d10core.dll"]),
    (
        "DirectX 9",
        &["d3d9.dll", "d3d9", "Direct3DCreate9", "D3DPERF_BeginEvent"],
    ),
    (
        "Vulkan",
        &[
            "vulkan-1.dll",
            "vulkan-1",
            "vkCreateInstance",
            "VK_ICD_FILENAMES",
        ],
    ),
    ("OpenGL", &["opengl32.dll", "wglCreateContext"]),
];
const INDIRECT: &[(&str, &[&str])] = &[
    (
        "DirectX 12",
        &[
            "d3d12.dll",
            "d3d12core.dll",
            "d3d12on7.dll",
            "sl.dlss_dx12.dll",
            "sl.reflex_dx12.dll",
            "sl.pcl_dx12.dll",
            "sl.dlss_g_dx12.dll",
            "sl.nis_dx12.dll",
            "ffx_backend_dx12",
            "ffx_fsr3",
            "libxess.dll",
            "libxess_fg.dll",
            "amd_fidelityfx_dx12",
            "dxil.dll",
        ],
    ),
    (
        "DirectX 11",
        &[
            "sl.dlss_dx11.dll",
            "sl.reflex_dx11.dll",
            "sl.pcl_dx11.dll",
            "ffx_backend_dx11",
            "ffx_fsr2_api",
            "libxess_dx11.dll",
        ],
    ),
    (
        "Vulkan",
        &["sl.dlss_vk.dll", "sl.reflex_vk.dll", "vk_layer_", "amdvlk"],
    ),
];

pub fn classify_api(image: &pe::Image) -> (Option<&'static str>, Vec<String>) {
    let dlls: Vec<_> = image
        .imports
        .iter()
        .chain(&image.delay_imports)
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let mut direct = Vec::new();
    let mut indirect = Vec::new();
    let mut evidence = BTreeSet::new();
    for (pass, groups) in [(false, DIRECT), (true, INDIRECT)] {
        for &(api, markers) in groups {
            if pass && direct.contains(&api) {
                continue;
            }
            let mut found = false;
            for marker in markers {
                let needle = marker.to_ascii_lowercase();
                let kind = if dlls.iter().any(|dll| dll.contains(&needle)) {
                    "import"
                } else if image
                    .strings
                    .iter()
                    .any(|s| s.to_ascii_lowercase().contains(&needle))
                {
                    "string"
                } else {
                    continue;
                };
                found = true;
                let prefix = if pass { "indirect-" } else { "" };
                evidence.insert(format!("{prefix}{kind}:{marker}"));
            }
            if found {
                if pass {
                    indirect.push(api);
                } else {
                    direct.push(api);
                }
            }
        }
    }
    (
        direct.first().or(indirect.first()).copied(),
        evidence.into_iter().collect(),
    )
}

// Custom deserializers map recognized wire values to these static labels;
// they never borrow a string from the cache document.
type StaticLabel = &'static str;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Game {
    pub appid: String,
    pub name: String,
    pub install_dir: PathBuf,
    pub library: PathBuf,
    pub steam_root: PathBuf,
    pub proton_prefix: Option<PathBuf>,
    pub proton_tool: Option<String>,
    pub launch_exe: Option<PathBuf>,
    pub bitness: Option<u8>,
    #[serde(deserialize_with = "deserialize_api")]
    pub rendering_api: Option<StaticLabel>,
    pub api_evidence: Vec<String>,
    pub native_dlss: Vec<PathBuf>,
    pub nvngx_dlssnr: Vec<PathBuf>,
    pub reshade_files: Vec<PathBuf>,
    #[serde(deserialize_with = "deserialize_source")]
    pub source: StaticLabel,
    pub detection_complete: Option<bool>,
    pub detection_warnings: Vec<String>,
    pub detection_directories: usize,
    pub detection_entries: usize,
}

#[derive(Clone, Copy)]
pub struct Budget {
    pub directories: usize,
    pub entries: usize,
    pub time: Duration,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            directories: 4096,
            entries: 100_000,
            time: Duration::from_secs(2),
        }
    }
}

fn lower_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase()
}

fn exe_score(path: &Path) -> i64 {
    const MIB: u64 = 1024 * 1024;
    let size = path.metadata().map_or(0, |m| m.len());
    (size / MIB).min(400) as i64 - if size < MIB { 50 } else { 0 }
        + i64::from(path.parent().is_some_and(|p| {
            matches!(
                lower_name(p).as_str(),
                "win64" | "x64" | "bin64" | "binaries"
            )
        }))
        + i64::from(
            path.file_stem()
                .is_some_and(|s| matches!(s.to_ascii_lowercase().to_str(), Some("game" | "main"))),
        )
}

impl Game {
    fn incomplete(&mut self, warning: String) {
        self.detection_complete = Some(false);
        self.detection_warnings.push(warning);
    }

    pub fn detect(&mut self, budget: Budget) {
        self.detection_complete = Some(true);
        self.detection_warnings.clear();
        self.detection_directories = 0;
        self.detection_entries = 0;
        self.native_dlss.clear();
        self.nvngx_dlssnr.clear();
        self.reshade_files.clear();
        let started = Instant::now();
        let mut exes = Vec::new();
        let mut stack = vec![(self.install_dir.clone(), 0, true)];
        'walk: while let Some((dir, depth, allow_exe)) = stack.pop() {
            let exhausted = if started.elapsed() >= budget.time {
                Some("time")
            } else if self.detection_directories >= budget.directories {
                Some("directory")
            } else {
                None
            };
            if let Some(reason) = exhausted {
                self.incomplete(format!(
                    "game discovery incomplete: {reason} budget exhausted"
                ));
                break;
            }
            self.detection_directories += 1;
            let entries = match fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(err) => {
                    self.incomplete(format!(
                        "game discovery could not read {}: {err}",
                        dir.display()
                    ));
                    continue;
                }
            };
            for entry in entries {
                let exhausted = if self.detection_entries >= budget.entries {
                    Some("entry")
                } else if started.elapsed() >= budget.time {
                    Some("time")
                } else {
                    None
                };
                if let Some(reason) = exhausted {
                    self.incomplete(format!(
                        "game discovery incomplete: {reason} budget exhausted"
                    ));
                    break 'walk;
                }
                self.detection_entries += 1;
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(err) => {
                        self.incomplete(format!(
                            "game discovery could not read {}: {err}",
                            dir.display()
                        ));
                        break;
                    }
                };
                let path = entry.path();
                let lower = lower_name(&path);
                let kind = match entry.file_type() {
                    Ok(kind) => kind,
                    Err(err) => {
                        self.incomplete(format!(
                            "game discovery could not read {}: {err}",
                            path.display()
                        ));
                        continue;
                    }
                };
                if kind.is_dir() {
                    let pruned = PRUNED.contains(&lower.as_str());
                    if (!pruned || matches!(lower.as_str(), "plugins" | "mods" | "config"))
                        && !BACKUPS.contains(&lower.as_str())
                    {
                        stack.push((path, depth + 1, allow_exe && !pruned));
                    }
                    continue;
                }
                if !kind.is_file() && !(kind.is_symlink() && path.is_file()) {
                    continue;
                }
                match lower.as_str() {
                    "nvngx_dlss.dll" | "nvngx_dlssg.dll" | "nvngx_dlssd.dll" => {
                        self.native_dlss.push(path)
                    }
                    "nvngx_dlssnr.dll" => self.nvngx_dlssnr.push(path),
                    "reshade.ini" => self.reshade_files.push(path),
                    _ if depth <= 4
                        && allow_exe
                        && lower.ends_with(".exe")
                        && !EXCLUDED.iter().any(|part| lower.contains(part))
                        && kind.is_file() =>
                    {
                        exes.push(path);
                    }
                    _ => (),
                }
            }
        }
        exes.sort_by_cached_key(|p| (-exe_score(p), p.as_os_str().len()));
        let mut fallback = None;
        let mut selected = None;
        for path in exes.iter().take(60) {
            let Some(image) = pe::inspect(path)
                .ok()
                .flatten()
                .filter(|image| !image.is_dll)
            else {
                continue;
            };
            let (api, evidence) = classify_api(&image);
            let candidate = (path.clone(), image.bitness, api, evidence);
            if api.is_some() {
                selected = Some(candidate);
                break;
            }
            fallback.get_or_insert(candidate);
        }
        self.launch_exe = exes.into_iter().next();
        self.bitness = None;
        self.rendering_api = None;
        self.api_evidence.clear();
        if let Some((path, bitness, api, evidence)) = selected.or(fallback) {
            self.launch_exe = Some(path);
            self.bitness = Some(bitness);
            self.rendering_api = api;
            self.api_evidence = evidence;
        }
        let mut dirs = vec![self.install_dir.clone()];
        if let Some(dir) = self.launch_exe.as_deref().and_then(Path::parent) {
            if dir != self.install_dir {
                dirs.push(dir.to_owned());
            }
        }
        for dir in dirs {
            let ini = dir.join("ReShade.ini");
            let proxies: Vec<_> = RESHADE
                .iter()
                .map(|name| dir.join(name))
                .filter(|p| p.is_file())
                .collect();
            if ini.is_file() && !proxies.is_empty() {
                for path in std::iter::once(ini).chain(proxies) {
                    if !self.reshade_files.contains(&path) {
                        self.reshade_files.push(path);
                    }
                }
            }
        }
        if self.rendering_api.is_none()
            && ["UnityPlayer.dll", "UE4Game", "UE5"]
                .iter()
                .any(|marker| self.install_dir.join(marker).exists())
        {
            self.rendering_api = Some("DirectX 11");
            self.api_evidence.push("engine-marker".into());
        }
    }
}

fn read_text(path: &Path) -> io::Result<String> {
    const LIMIT: u64 = 16 * 1024 * 1024;
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Steam metadata exceeds size limit",
        ));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn text<'a>(block: &'a vdf::Block, key: &str) -> &'a str {
    match block.get(key) {
        Some(vdf::Value::Text(value)) => value,
        _ => "",
    }
}

pub fn libraries(root: &Path) -> Vec<PathBuf> {
    let apps = root.join("steamapps");
    if !apps.is_dir() {
        return Vec::new();
    }
    let mut libraries = vec![root.to_owned()];
    if let Some(doc) = read_text(&apps.join("libraryfolders.vdf"))
        .ok()
        .and_then(|s| vdf::parse(&s).ok())
    {
        if let Some(vdf::Value::Block(block)) = doc.get("libraryfolders") {
            for (_, value) in &block.0 {
                let vdf::Value::Block(entry) = value else {
                    continue;
                };
                let value = text(entry, "path");
                let path = PathBuf::from(value);
                if !value.is_empty()
                    && path.join("steamapps").is_dir()
                    && !libraries.contains(&path)
                {
                    libraries.push(path);
                }
            }
        }
    }
    libraries
}

fn deserialize_api<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<&'static str>, D::Error> {
    Option::<String>::deserialize(d)?
        .map(|name| {
            DIRECT
                .iter()
                .chain(INDIRECT)
                .find(|(api, _)| *api == name)
                .map(|(api, _)| *api)
                .ok_or_else(|| serde::de::Error::custom("unknown detection API"))
        })
        .transpose()
}

fn deserialize_source<'de, D: serde::Deserializer<'de>>(d: D) -> Result<&'static str, D::Error> {
    match String::deserialize(d)?.as_str() {
        "steam" => Ok("steam"),
        "folder" => Ok("folder"),
        _ => Err(serde::de::Error::custom("unknown game source")),
    }
}

pub fn scan_manifest(library: &Path, manifest: &Path, root: &Path, budget: Budget) -> Option<Game> {
    let mut game = manifest_game(library, manifest, root)?;
    game.detect(budget);
    Some(game)
}

fn manifest_game(library: &Path, manifest: &Path, root: &Path) -> Option<Game> {
    let doc = vdf::parse(&read_text(manifest).ok()?).ok()?;
    let Some(vdf::Value::Block(state)) = doc.get("AppState") else {
        return None;
    };
    let appid = text(state, "appid").trim();
    let dirname = text(state, "installdir").trim();
    let mut components = Path::new(dirname).components();
    if appid.is_empty()
        || !appid.bytes().all(|byte| byte.is_ascii_digit())
        || !matches!(components.next(), Some(Component::Normal(_)))
        || components.next().is_some()
    {
        return None;
    }
    let install_dir = library.join("steamapps/common").join(dirname);
    if !install_dir.is_dir() {
        return None;
    }
    let compat = root.join("steamapps/compatdata").join(appid);
    let prefix = compat.join("pfx");
    Some(Game {
        appid: appid.into(),
        name: match text(state, "name") {
            "" => dirname,
            name => name,
        }
        .into(),
        install_dir,
        library: library.to_owned(),
        steam_root: root.to_owned(),
        proton_tool: prefix
            .is_dir()
            .then(|| {
                read_text(&compat.join("config_info"))
                    .ok()?
                    .lines()
                    .map(str::trim)
                    .find(|s| !s.is_empty() && !s.starts_with('#'))
                    .map(str::to_owned)
            })
            .flatten(),
        proton_prefix: prefix.is_dir().then_some(prefix),
        source: "steam",
        ..Game::default()
    })
}

pub fn is_non_game(game: &Game) -> bool {
    let name = game.name.to_lowercase();
    let starts_word = |word: &str| {
        name.strip_prefix(word).is_some_and(|rest| {
            rest.chars()
                .next()
                .is_none_or(|c| !c.is_alphanumeric() && c != '_')
        })
    };
    [
        "228980", "1070560", "1391110", "1628350", "4183110", "1826330", "1493710", "4628710",
        "2805730", "961940", "2348590",
    ]
    .contains(&game.appid.as_str())
        || starts_word("proton")
        || starts_word("steamvr")
        || [
            "steam linux runtime",
            "steamworks common redistributables",
            "steam audio",
            "easyanticheat",
            "battleye",
            "steam play",
        ]
        .iter()
        .any(|p| name.starts_with(p))
        || ["steamworks shared", "steamlinuxruntime", "proton"]
            .contains(&lower_name(&game.install_dir).as_str())
        || (game.detection_complete != Some(false)
            && game.launch_exe.is_none()
            && game.native_dlss.is_empty()
            && game.nvngx_dlssnr.is_empty())
}

pub fn scan(root: &Path, budget: Budget) -> Vec<Game> {
    scan_with(root, |library, manifest| {
        scan_manifest(library, manifest, root, budget)
    })
}

fn scan_with(root: &Path, mut detect: impl FnMut(&Path, &Path) -> Option<Game>) -> Vec<Game> {
    let mut games = Vec::new();
    for library in libraries(root) {
        let Ok(entries) = fs::read_dir(library.join("steamapps")) else {
            continue;
        };
        let mut manifests: Vec<_> = entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name();
                let name = name.to_str()?;
                (name.starts_with("appmanifest_") && name.ends_with(".acf")).then(|| entry.path())
            })
            .collect();
        manifests.sort();
        games.extend(
            manifests
                .iter()
                .filter_map(|path| detect(&library, path))
                .filter(|game| !is_non_game(game)),
        );
    }
    games.sort_by_cached_key(|game| game.name.to_lowercase());
    games
}
