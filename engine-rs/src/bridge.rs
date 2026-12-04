//! A1 bridge preview and journaled installation.
mod acquisition;
mod install;
use crate::{
    anticheat, model,
    plan::{Action, ActionKind, Check, Missing, RoutePlan, Severity},
    providers,
    steam::Game,
    steamconfig::SteamState,
    weights,
};
pub use acquisition::{acquire, AcquiredComponent};
pub use install::{install_local, VerifiedComponent};
use std::{
    collections::HashMap,
    fs::File,
    io::{self, Read},
    path::Path,
    sync::LazyLock,
};

pub const PROXY: &str = "dxgi.dll";
pub const CONFIG: &str = "dlss5-bridge.cfg";
pub const COMPONENTS: [(&str, &str); 3] = [
    ("dlss5-bridge", "action.reason_bridge"),
    ("addon-dlssnr-linux", "action.reason_addon"),
    ("addon-dlssnr-linux-forwarder", "action.reason_forwarder"),
];

// Copied from the legacy A1 translation catalogue. Embedded in the binary.
static MESSAGES: LazyLock<HashMap<String, HashMap<String, String>>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("bridge_messages.json")).expect("valid embedded A1 catalogue")
});

fn text(chinese: bool, key: &str) -> &'static str {
    &MESSAGES[if chinese { "zh" } else { "en" }][format!("a1.{key}").as_str()]
}

pub(crate) fn render(template: &str, values: &[(&str, &str)]) -> String {
    let mut output = String::new();
    let mut rest = template;
    while let Some((prefix, after)) = rest.split_once('{') {
        let Some((key, suffix)) = after.split_once('}') else {
            break;
        };
        output.push_str(prefix);
        let value = values
            .iter()
            .find(|(name, _)| *name == key)
            .expect("translation argument");
        output.push_str(value.1);
        rest = suffix;
    }
    output.push_str(rest);
    output
}

/// Check the selected executable's DXGI proxy, not a differently named proxy
/// or a ReShade installation elsewhere in the game tree.
pub(crate) fn has_reshade_proxy(dir: &Path) -> io::Result<bool> {
    let proxy = dir.join(PROXY);
    if !dir.join("ReShade.ini").is_file() || !proxy.is_file() {
        return Ok(false);
    }
    const MARKER: &[u8] = b"ReShade";
    let mut file = File::open(proxy)?.take(64 * 1024 * 1024);
    let mut buf = [0; 8192];
    let mut carry = 0;
    loop {
        let n = file.read(&mut buf[carry..])?;
        if n == 0 {
            return Ok(false);
        }
        let filled = carry + n;
        if buf[..filled].windows(MARKER.len()).any(|w| w == MARKER) {
            return Ok(true);
        }
        carry = filled.min(MARKER.len() - 1);
        buf.copy_within(filled - carry..filled, 0);
    }
}

pub fn launch_options(game: &Game, chinese: bool) -> (String, String) {
    let tool = game.proton_tool.as_deref();
    let probe = tool.unwrap_or_default().to_lowercase();
    let custom = ["cachyos", "ge", "wine-ge", "glorious"]
        .iter()
        .any(|tag| probe.contains(tag));
    let variable = if custom {
        "PROTON_FORCE_NVAPI"
    } else {
        "PROTON_ENABLE_NVAPI"
    };
    let key = if custom {
        "launch.note.custom"
    } else {
        "launch.note.valve"
    };
    let note = render(
        text(chinese, key),
        &[(
            "tool",
            tool.filter(|name| !name.is_empty())
                .unwrap_or_else(|| text(chinese, "proton.unknown")),
        )],
    );
    (
        format!("{variable}=1 WINEDLLOVERRIDES=\"dxgi=n,b\" %command%"),
        note,
    )
}

pub fn render_config(synth: bool, vk_mirror: bool) -> String {
    let mut config = format!("; DLSS 5 Bridge configuration written by nvfku.\n; The bridge rewrites unknown keys from its own defaults, so this file is\n; rewritten from scratch rather than merged: it is ours, not the user's.\nunwrap=0\nsynth={}\nvk_mirror={}\n", u8::from(synth), u8::from(vk_mirror));
    if synth {
        config
            .push_str("; substitute path: needs nvngx_dlss.dll >= 3.1.13 beside the executable\n");
    }
    config
}

fn human_size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    for unit in ["KiB", "MiB", "GiB"] {
        if value < 1024.0 || unit == "GiB" {
            return format!("{value:.1} {unit}");
        }
        value /= 1024.0;
    }
    unreachable!()
}

pub fn plan(
    game: &Game,
    candidates: Result<&[model::Candidate], &str>,
    steam: Result<&SteamState, &str>,
    chinese: bool,
) -> RoutePlan {
    use Severity::{Blocker, Ok as Ready, Warning};
    let tr = |key: &str| text(chinese, key);
    let exe_dir = game
        .launch_exe
        .as_deref()
        .and_then(Path::parent)
        .unwrap_or(&game.install_dir);
    let (options, note) = launch_options(game, chinese);
    let mut plan = RoutePlan {
        route: "a1".into(),
        title: tr("title").into(),
        game: game.name.clone(),
        game_dir: game.install_dir.clone(),
        summary: tr("summary").into(),
        detail: tr("detail").into(),
        launch_options: Some(options.clone()),
        launch_options_note: Some(note),
        steam_running: steam.as_ref().is_ok_and(|state| state.running()),
        manual_steps: [
            "manual.install_reshade",
            "manual.launch",
            "manual.overlay",
            "manual.f10",
            "manual.check_log",
        ]
        .into_iter()
        .map(|k| tr(k).into())
        .collect(),
        ..RoutePlan::default()
    };
    let mut check = |key, severity, detail: String, fix: Option<&str>| {
        plan.checks.push(Check {
            name: tr(key).into(),
            severity,
            detail,
            fix: fix.map(str::to_owned),
        })
    };
    let mut action = |kind, destination, source, reason, optional| {
        plan.actions.push(Action {
            kind,
            destination,
            source,
            reason,
            optional,
        })
    };
    match game.rendering_api {
        Some(api @ ("DirectX 11" | "DirectX 12")) => check(
            "check.api",
            Ready,
            render(tr("check.api.ok_detail"), &[("api", api), ("dll", PROXY)]),
            None,
        ),
        Some("Vulkan") => check(
            "check.api",
            Blocker,
            tr("check.api.vulkan_detail").into(),
            Some(tr("vulkan_note")),
        ),
        _ => {
            let evidence = game.api_evidence.join(tr("sep.comma"));
            let evidence = if evidence.is_empty() {
                tr("check.api.no_evidence")
            } else {
                &evidence
            };
            check(
                "check.api",
                Warning,
                render(tr("check.api.unknown_detail"), &[("evidence", evidence)]),
                Some(tr("check.api.fix")),
            );
        }
    }
    match game.bitness {
        Some(64) => check(
            "check.bitness",
            Ready,
            render(tr("check.bitness.ok_detail"), &[("bits", "64")]),
            None,
        ),
        Some(32) => check(
            "check.bitness",
            Blocker,
            tr("check.bitness.block_detail").into(),
            Some(tr("check.bitness.block_fix")),
        ),
        _ => check(
            "check.bitness",
            Warning,
            tr("unknown").into(),
            Some(tr("check.bitness.fix")),
        ),
    }
    if let Some(prefix) = &game.proton_prefix {
        check(
            "check.prefix",
            Ready,
            render(
                tr("check.prefix.ok_detail"),
                &[
                    ("prefix", &prefix.to_string_lossy()),
                    (
                        "tool",
                        game.proton_tool
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .unwrap_or(tr("unknown")),
                    ),
                ],
            ),
            None,
        );
        match prefix.join("drive_c/windows/system32/nvngx.dll").metadata() {
            Ok(meta) if meta.is_file() => check(
                "check.ngx",
                Ready,
                render(
                    tr("check.ngx.ok_detail"),
                    &[("size", &human_size(meta.len()))],
                ),
                None,
            ),
            _ => check(
                "check.ngx",
                Warning,
                tr("check.ngx.warn_detail").into(),
                Some(tr("check.ngx.fix")),
            ),
        }
    } else {
        check(
            "check.prefix",
            Warning,
            tr("check.prefix.warn_detail").into(),
            Some(tr("check.prefix.fix")),
        );
    }
    let reshade = game
        .launch_exe
        .as_deref()
        .and_then(Path::file_name)
        .filter(|_| matches!(has_reshade_proxy(exe_dir), Ok(true)));
    if let Some(exe) = reshade {
        check(
            "check.reshade",
            Ready,
            render(
                tr("check.reshade.ok_detail"),
                &[("exe", &exe.to_string_lossy())],
            ),
            None,
        );
    } else {
        check(
            "check.reshade",
            Warning,
            tr("check.reshade.warn_detail").into(),
            Some(tr("check.reshade.fix")),
        );
        action(
            ActionKind::Note,
            tr("action.reshade_install").into(),
            None,
            tr("action.reshade_not_redistributed").into(),
            false,
        );
    }
    let pinned = providers::pinned();
    for (key, reason) in COMPONENTS {
        let (_, component) = pinned
            .iter()
            .find(|(k, _)| *k == key)
            .expect("pinned A1 component");
        let destination = exe_dir.join(&component.filename);
        let state = tr(if destination.is_file() {
            "action.state_present"
        } else {
            "action.state_to_install"
        });
        action(
            ActionKind::Copy,
            destination.display().to_string(),
            Some(format!(
                "{} {} ({state})",
                component.name, component.version
            )),
            tr(reason).into(),
            false,
        );
    }
    action(
        ActionKind::Write,
        exe_dir.join(CONFIG).display().to_string(),
        None,
        tr("action.write_cfg_reason").into(),
        false,
    );
    if game.native_dlss.is_empty() {
        check(
            "check.native_dlss",
            Warning,
            tr("check.native_dlss.warn_detail").into(),
            Some(tr("check.native_dlss.fix")),
        );
        plan.missing.push(Missing {
            what: tr("missing.substitute.what").into(),
            why: tr("missing.substitute.why").into(),
            how_to_get: tr("missing.substitute.how").into(),
            blocking: false,
        });
    } else {
        check(
            "check.native_dlss",
            Ready,
            render(
                tr("check.native_dlss.ok_detail"),
                &[("count", &game.native_dlss.len().to_string())],
            ),
            None,
        );
        action(
            ActionKind::Note,
            tr("action.leave_synth").into(),
            None,
            tr("action.native_dlss_reason").into(),
            false,
        );
    }
    let hash = &model::TESTED_SHA256[..16];
    let copy_model = |best: &model::Candidate, reason: &str| Action {
        kind: ActionKind::Copy,
        destination: exe_dir.join(model::NAME).display().to_string(),
        source: Some(best.path.display().to_string()),
        reason: tr(reason).into(),
        optional: best.path.parent() == Some(exe_dir),
    };
    let items = candidates.unwrap_or_default();
    if let Some(best) = items
        .iter()
        .find(|candidate| candidate.verdict == model::Verdict::Tested)
    {
        check(
            "check.nr_model",
            Ready,
            render(
                tr("check.nr_model.ok_detail"),
                &[("path", &best.path.to_string_lossy())],
            ),
            None,
        );
        let copy = copy_model(best, "action.model_reason_tested");
        action(
            copy.kind,
            copy.destination,
            copy.source,
            copy.reason,
            copy.optional,
        );
        if items.len() > 1 {
            check(
                "check.nr_model_multiple",
                Warning,
                render(
                    tr("check.nr_model.multiple_detail"),
                    &[("count", &items.len().to_string())],
                ),
                Some(tr("check.nr_model.multiple_fix")),
            );
        }
    } else if let Some(best) = items
        .iter()
        .find(|candidate| candidate.verdict == model::Verdict::Untested)
    {
        let digest = best.sha256.as_deref().unwrap_or(tr("unknown"));
        let short: String = digest.chars().take(16).collect();
        let fix = render(tr("check.nr_model.fix"), &[("sha", hash)]);
        check(
            "check.nr_model",
            Warning,
            render(
                tr("check.nr_model.warn_detail"),
                &[
                    ("count", &items.len().to_string()),
                    ("path", &best.path.to_string_lossy()),
                    ("sha", &short),
                ],
            ),
            Some(&fix),
        );
        if let Some(build) = weights::BUILDS.iter().find(|b| b.tested && b.downloadable) {
            if let Some(url) = build.url {
                action(
                    ActionKind::Fetch,
                    url.into(),
                    Some(build.label.into()),
                    render(tr("action.model_fetch_reason"), &[("sha", hash)]),
                    true,
                );
            }
        }
        let alternatives: Vec<_> = items
            .iter()
            .filter(|candidate| candidate.sha256 != best.sha256)
            .take(3)
            .map(|c| {
                let sha: String = c
                    .sha256
                    .as_deref()
                    .unwrap_or(tr("unknown"))
                    .chars()
                    .take(12)
                    .collect();
                render(
                    tr("check.nr_model.alt_detail"),
                    &[("sha", &sha), ("path", &c.path.to_string_lossy())],
                )
            })
            .collect();
        if !alternatives.is_empty() {
            check(
                "check.nr_model_alternatives",
                Warning,
                alternatives.join(tr("sep.semicolon")),
                Some(tr("check.nr_model.alt_fix")),
            );
        }
        let copy = copy_model(best, "action.model_reason_untested");
        action(
            copy.kind,
            copy.destination,
            copy.source,
            copy.reason,
            copy.optional,
        );
    } else {
        let missing = render(tr("check.nr_model.block_detail"), &[("name", model::NAME)]);
        check(
            "check.nr_model",
            Blocker,
            candidates.err().map_or(missing, str::to_owned),
            Some(tr("check.nr_model.block_fix")),
        );
        plan.missing.push(Missing {
            what: render(
                tr("missing.model.what"),
                &[
                    ("name", model::NAME),
                    ("size", &human_size(model::TESTED_SIZE)),
                    ("sha", hash),
                ],
            ),
            why: tr("missing.model.why").into(),
            how_to_get: tr("missing.model.how").into(),
            blocking: true,
        });
    }
    let key = "check.launch_options";
    match steam {
        Err(error) => check(
            key,
            Warning,
            error.into(),
            Some(tr("check.launch_options.fix_error")),
        ),
        Ok(state) if state.config_error.is_some() => check(
            key,
            Warning,
            state.config_error.clone().unwrap_or_default(),
            Some(tr("check.launch_options.fix_error")),
        ),
        Ok(state) if state.running() => {
            let pids = state
                .running_pids
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            check(
                key,
                Warning,
                render(tr("check.launch_options.blocked"), &[("pids", &pids)]),
                Some(tr("check.launch_options.fix_running")),
            );
        }
        Ok(_) => check(key, Ready, tr("check.launch_options.ok").into(), None),
    }
    if game.source == "steam" {
        action(
            ActionKind::LaunchOption,
            options,
            None,
            tr("action.launch_option_reason").into(),
            false,
        );
    }
    let ac = anticheat::detect(game);
    if !ac.permits_install() {
        check(
            "check.anticheat",
            Blocker,
            if ac.products.is_empty() {
                if chinese {
                    "检查未完成"
                } else {
                    "inspection incomplete"
                }
                .into()
            } else {
                render(
                    tr("check.anticheat.detail"),
                    &[("list", &ac.products.join(tr("sep.comma")))],
                )
            },
            Some(tr("check.anticheat.fix")),
        );
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn reshade_requires_a_marker_in_the_selected_proxy_and_an_ini() {
        let root = tempfile::tempdir().unwrap();
        let ini = root.path().join("ReShade.ini");
        let proxy = root.path().join(PROXY);
        let mut bytes = vec![0; 8190];
        bytes.extend_from_slice(b"ReShade");
        fs::write(&proxy, &bytes).unwrap();
        assert!(!has_reshade_proxy(root.path()).unwrap());
        fs::write(ini, []).unwrap();
        assert!(has_reshade_proxy(root.path()).unwrap());
        fs::write(root.path().join("d3d11.dll"), &bytes).unwrap();
        fs::write(proxy, b"different proxy").unwrap();
        assert!(!has_reshade_proxy(root.path()).unwrap());
    }

    #[test]
    fn preview_preserves_locale_launch_options_and_safety_gates() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let mut game = Game {
            install_dir: dir.into(),
            launch_exe: Some(dir.join("Game.exe")),
            name: "Fixture".into(),
            source: "steam",
            bitness: Some(64),
            rendering_api: Some("DirectX 12"),
            proton_tool: Some("GE-Proton".into()),
            ..Game::default()
        };
        let steam = SteamState {
            running_pids: vec![12],
            config: None,
            current: None,
            config_error: None,
        };
        let candidates = [model::Candidate {
            path: dir.join(model::NAME),
            size: model::TESTED_SIZE,
            sha256: Some(model::TESTED_SHA256.into()),
            verdict: model::Verdict::Tested,
            inside_game: true,
        }];
        let zh = plan(&game, Ok(&candidates), Ok(&steam), true);
        assert_eq!(zh.title, "ReShade 叠层");
        assert_eq!(zh.checks[0].name, "渲染 API");
        assert!(zh.steam_running);
        assert!(zh.viable());
        assert_eq!(
            zh.launch_options.as_deref(),
            Some("PROTON_FORCE_NVAPI=1 WINEDLLOVERRIDES=\"dxgi=n,b\" %command%")
        );
        assert!(!dir.join(CONFIG).exists());
        assert!(!dir.join(model::NAME).exists());

        game.proton_tool = Some("Proton 9.0".into());
        game.rendering_api = Some("Vulkan");
        let en = plan(&game, Ok(&candidates), Ok(&steam), false);
        assert_eq!(en.checks[0].name, "rendering API");
        assert_eq!(en.checks[0].severity, Severity::Blocker);
        assert!(en
            .launch_options
            .unwrap()
            .starts_with("PROTON_ENABLE_NVAPI=1 "));

        game.rendering_api = Some("DirectX 12");
        let no_model = plan(&game, Ok(&[]), Ok(&steam), false);
        assert!(no_model.missing.iter().any(|item| item.blocking));
        assert!(!no_model.viable());
        fs::write(dir.join("BattlEye.ini"), []).unwrap();
        let unsafe_game = plan(&game, Ok(&candidates), Ok(&steam), false);
        assert!(unsafe_game
            .checks
            .iter()
            .any(|c| c.name == "anti-cheat" && c.severity == Severity::Blocker));
    }
}
