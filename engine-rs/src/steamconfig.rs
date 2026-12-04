//! Steam preflight and guarded launch-option edits. Never selects an account by guesswork.
mod standalone;
use crate::vdf::{self, Value};
pub use standalone::{inspect_options, write_options, WriteResult};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const CLIENT_SUFFIXES: &[&[u8]] = &[b"ubuntu12_32/steam", b"ubuntu12_64/steam", b"steam.sh"];

pub fn running_steam_processes(proc_root: &Path) -> io::Result<Vec<u32>> {
    let mut pids = Vec::new();
    for entry in fs::read_dir(proc_root)? {
        let entry = match entry {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            other => other?,
        };
        let name = entry.file_name();
        let Some(pid) = name
            .to_str()
            .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let raw = match fs::read(entry.path().join("cmdline")) {
            Ok(raw) => raw,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                ) || e.raw_os_error() == Some(3) =>
            {
                continue
            }
            Err(e) => return Err(e),
        };
        let argv0 = raw.split(|b| *b == 0).next().unwrap_or_default();
        if CLIENT_SUFFIXES.iter().any(|suffix| argv0.ends_with(suffix)) {
            pids.push(pid);
        }
    }
    pids.sort_unstable();
    Ok(pids)
}

pub fn config_file(root: &Path) -> io::Result<PathBuf> {
    let accounts = root.join("userdata");
    let mut configs = Vec::new();
    match fs::read_dir(&accounts) {
        Ok(entries) => {
            for entry in entries {
                let path = entry?.path().join("config/localconfig.vdf");
                match fs::metadata(&path) {
                    Ok(meta) if meta.is_file() => configs.push(path),
                    Ok(_) => (),
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                        ) => {}
                    Err(e) => return Err(e),
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    configs.sort();
    match configs.len() {
        0 => Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no localconfig.vdf found; has Steam been started at least once on this machine?",
        )),
        1 => Ok(configs.pop().expect("one account")),
        _ => {
            let ids = configs
                .iter()
                .filter_map(|p| p.ancestors().nth(2)?.file_name())
                .map(|id| id.to_string_lossy())
                .collect::<Vec<_>>()
                .join(", ");
            Err(io::Error::other(format!("several Steam accounts exist ({ids}); pass one explicitly rather than letting this tool guess")))
        }
    }
}

#[derive(Debug)]
pub struct SteamState {
    pub running_pids: Vec<u32>,
    pub config: Option<PathBuf>,
    pub current: Option<String>,
    pub config_error: Option<String>,
}

impl SteamState {
    pub fn running(&self) -> bool {
        !self.running_pids.is_empty()
    }
}

/// Inspect Steam state without touching user configuration. Failure to inspect
/// the process table is distinct from an observed empty process list.
pub fn inspect(root: &Path, proc_root: &Path, appid: &str) -> io::Result<SteamState> {
    let mut state = SteamState {
        running_pids: running_steam_processes(proc_root)?,
        config: None,
        current: None,
        config_error: None,
    };
    let result = (|| {
        let config = config_file(&root.canonicalize()?)?;
        state.config = Some(config.clone());
        let text = fs::read_to_string(config)?;
        read_launch_options(&text, appid)
            .map_err(|message| io::Error::new(io::ErrorKind::InvalidData, message))
    })();
    match result {
        Ok(current) => state.current = current,
        Err(error) => state.config_error = Some(error.to_string()),
    }
    Ok(state)
}

const APPS_KEYS: &[&str] = &["UserLocalConfigStore", "Software", "Valve", "Steam", "apps"];

pub fn read_launch_options(text: &str, appid: &str) -> Result<Option<String>, &'static str> {
    if appid.is_empty() || !appid.bytes().all(|b| b.is_ascii_digit()) {
        return Err("invalid Steam appid");
    }
    let document = vdf::parse_unique(text)?;
    let mut block = &document;
    for key in APPS_KEYS {
        // Steam KeyValues uses case-insensitive keys. Reject case aliases, too.
        let mut matches = block
            .0
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case(key));
        let Some((_, Value::Block(next))) = matches.next() else {
            return Err("the Steam apps section was not found; refusing to guess");
        };
        if matches.next().is_some() {
            return Err("ambiguous Steam config section");
        }
        block = next;
    }
    let app = match block.get(appid) {
        Some(Value::Block(app)) => app,
        Some(Value::Text(_)) => return Err("Steam app entry is not a block"),
        None => return Ok(None),
    };
    let mut matches = app
        .0
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("LaunchOptions"));
    let value = matches.next();
    if matches.next().is_some() {
        return Err("ambiguous Steam launch options");
    }
    match value {
        Some((_, Value::Text(value))) => Ok(Some(value.clone())),
        Some(_) => Err("Steam launch options are not text"),
        None => Ok(None),
    }
}

/// Change only the selected app's launch-option tokens. The caller must
/// separately enforce the process and transaction gates before writing.
pub fn edit_launch_options(
    text: &str,
    appid: &str,
    value: Option<&str>,
) -> Result<String, &'static str> {
    if value.is_some_and(|v| v.trim().is_empty() || v.contains(['\n', '\r', '\0'])) {
        return Err("invalid launch-option value");
    }
    let current = read_launch_options(text, appid)?;
    if current.as_deref() == value {
        return Ok(text.to_owned());
    }
    let mut keys = APPS_KEYS.to_vec();
    keys.push(appid);
    let encoded = value.map(|v| format!("\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\"")));
    let mut output = text.to_owned();
    if current.is_some() {
        keys.push("LaunchOptions");
        let (key, token) = vdf::locate(text, &keys)?.ok_or("unable to locate launch options")?;
        if let Some(encoded) = encoded {
            output.replace_range(token, &encoded);
        } else {
            // Preserve whitespace and comments even when deleting the pair.
            output.replace_range(token, "");
            output.replace_range(key, "");
        }
    } else if let Some(encoded) = encoded {
        let (_, brace) = vdf::locate(text, &keys)?.ok_or("appid has no block under Steam apps")?;
        let line_start = text[..brace.start].rfind('\n').map_or(0, |n| n + 1);
        let indent: String = text[line_start..brace.start]
            .chars()
            .take_while(|c| matches!(c, ' ' | '\t'))
            .collect();
        let (newline, after_line) = if text[brace.end..].starts_with("\r\n") {
            ("\r\n", Some(brace.end + 2))
        } else if text[brace.end..].starts_with('\n') {
            ("\n", Some(brace.end + 1))
        } else {
            ("\n", None)
        };
        if let Some(index) = after_line {
            output.insert_str(
                index,
                &format!("{indent}\t\"LaunchOptions\"\t\t{encoded}{newline}"),
            );
        } else {
            output.insert_str(brace.end, &format!(" \"LaunchOptions\" {encoded} "));
        }
    }
    if read_launch_options(&output, appid)?.as_deref() != value {
        return Err("Steam launch-option edit failed verification");
    }
    Ok(output)
}
