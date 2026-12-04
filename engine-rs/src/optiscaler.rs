//! Configuration and payload selection shared by A2 planning and installation.
mod install;
mod preview;
pub use install::{install_local, InstallResult};
pub use preview::plan;

fn launch_options(proxy: &str) -> String {
    format!(
        r#"WINEDLLOVERRIDES="{}=n,b" %command%"#,
        proxy.trim_end_matches(".dll")
    )
}

use std::{io, path::Path};

pub const PROXY_CHOICES: &[&str] = &["dxgi.dll", "winmm.dll", "d3d11.dll", "d3d12.dll"];
const PAYLOAD_NAMES: &[&str] = &["optiscaler.dll", "optiscaler_x64.dll", "optiscaler_amd.dll"];
const PREFAB_NAMES: &[&str] = &[
    "dxgi.dll",
    "winmm.dll",
    "d3d11.dll",
    "d3d12.dll",
    "version.dll",
    "dinput8.dll",
];

pub fn select_proxy(
    dir: &Path,
    recorded: Option<&str>,
    installed: Option<&str>,
) -> io::Result<(&'static str, bool)> {
    // Only known names may become destinations, even if an old profile claims ownership.
    let recorded = recorded
        .map(|name| {
            PROXY_CHOICES
                .iter()
                .copied()
                .find(|&allowed| name == allowed)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid recorded OptiScaler proxy name",
                    )
                })
        })
        .transpose()?;
    let mut occupied = Vec::new();
    for &name in PROXY_CHOICES {
        match dir.join(name).symlink_metadata() {
            Ok(meta) => occupied.push((name, meta.is_file())),
            Err(err) if err.kind() == io::ErrorKind::NotFound => (),
            Err(err) => return Err(err),
        }
    }
    let taken = |name| occupied.iter().any(|&(entry, _)| entry == name);
    if let Some(name) = recorded {
        if installed == recorded && occupied.contains(&(name, true)) {
            return Ok((name, true));
        }
        if !taken(name) {
            return Ok((name, false));
        }
    }
    PROXY_CHOICES
        .iter()
        .copied()
        .find(|&name| !taken(name))
        .map(|name| (name, false))
        .ok_or_else(|| {
            let mut names: Vec<_> = occupied.into_iter().map(|(name, _)| name).collect();
            names.sort_unstable();
            io::Error::other(format!(
                "every proxy name this tool uses is already taken beside the executable: {}",
                names.join(", ")
            ))
        })
}

pub fn choose_payload<'a, P: AsRef<Path>>(extracted: &'a [P], preferred: &str) -> Option<&'a Path> {
    let preferred = preferred.to_ascii_lowercase();
    extracted
        .iter()
        .map(AsRef::as_ref)
        .filter_map(|path| {
            let name = path.file_name()?.to_str()?.to_ascii_lowercase();
            if !name.ends_with(".dll") {
                return None;
            }
            let category = if PAYLOAD_NAMES.contains(&name.as_str()) {
                0
            } else if PREFAB_NAMES.contains(&name.as_str()) {
                1
            } else {
                2
            };
            let text = path.to_string_lossy();
            let length = text.chars().count();
            let score = (
                category,
                !text.to_ascii_lowercase().contains("dx12"),
                length,
                category == 1 && name != preferred,
            );
            Some((score, path))
        })
        .min_by_key(|(score, _)| *score)
        .map(|(_, path)| path)
}

pub fn seed_ini<P: AsRef<Path>>(extracted: &[P]) -> Option<&Path> {
    extracted.iter().map(AsRef::as_ref).find(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("OptiScaler.ini"))
    })
}

pub fn render_ini(existing: Option<&str>, scale: i64) -> io::Result<String> {
    if !(25..=100).contains(&scale) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("working_scale must be between 25 and 100, got {scale}"),
        ));
    }
    const HEADER: &str = "[DlssNr]";
    let scale = format!("WorkingScale={scale}");
    let owned = [
        "Enabled=true",
        &scale,
        "ModelStyle=0",
        "NrIntensity=1.0",
        "StructureIntensity=1.0",
        "GlobalIntensity=1.0",
    ];
    let Some(existing) = existing.filter(|s| !s.is_empty()) else {
        return Ok(format!("; written by nvfku\n; OptiScaler's own keys are left to its overlay/UI.\n{HEADER}\n{}\n", owned.join("\n")));
    };
    let normalized = existing.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<_> = normalized.lines().collect();
    let Some(start) = lines
        .iter()
        .position(|line| line.trim().eq_ignore_ascii_case(HEADER))
    else {
        let mut out = lines;
        if out.last().is_some_and(|line| !line.trim().is_empty()) {
            out.push("");
        }
        out.push(HEADER);
        out.extend(owned);
        return Ok(format!("{}\n", out.join("\n").trim_end()));
    };
    let end = (start + 1..lines.len())
        .find(|&i| {
            let line = lines[i].trim();
            line.starts_with('[') && line.ends_with(']')
        })
        .unwrap_or(lines.len());
    let mut out = lines[..start].to_vec();
    out.push(HEADER);
    out.extend(owned);
    for &line in &lines[start + 1..end] {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with([';', '#']) {
            continue;
        }
        if let Some((key, _)) = trimmed.split_once('=') {
            if owned
                .iter()
                .filter_map(|setting| setting.split_once('='))
                .any(|(name, _)| key.trim().eq_ignore_ascii_case(name))
            {
                continue;
            }
        }
        out.push(line);
    }
    out.extend_from_slice(&lines[end..]);
    let mut previous_blank = false;
    out.retain(|line| {
        let blank = line.trim().is_empty();
        let keep = !blank || !previous_blank;
        previous_blank = blank;
        keep
    });
    Ok(format!("{}\n", out.join("\n").trim_end()))
}
