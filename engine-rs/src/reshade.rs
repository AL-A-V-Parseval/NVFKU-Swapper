//! ReShade prerequisite discovery, preview and staged game-file installation.
mod effects;
mod install;
mod proton;
use crate::{
    bridge,
    plan::{Action, ActionKind, Check, RoutePlan, Severity},
    steam::Game,
};
pub use effects::{fetch_effects, Effects};
pub use install::install_staged;
pub use proton::run_setup;
use std::{
    collections::HashMap,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::LazyLock,
};

pub const VERSION: &str = "6.8.0";
const SETUP: &str = "ReShade_Setup_6.8.0_Addon.exe";
const SETUP_SIZE: u64 = 4_318_424;
const SETUP_SHA256: &str = "afe4c8f13048306307983b8b3d41d5bf00a86820440b0e57dea10950e1176445";

/// Obtain only the pinned add-on build, using the legacy flat cache location.
pub fn fetch_setup<R: Read>(
    cache: &Path,
    offline: bool,
    transport: impl FnOnce(&str) -> io::Result<R>,
) -> io::Result<PathBuf> {
    let component = crate::providers::Component {
        id: "reshade".into(),
        name: SETUP.into(),
        version: VERSION.into(),
        url: format!("https://reshade.me/downloads/{SETUP}"),
        sha256: Some(SETUP_SHA256.into()),
        size: Some(SETUP_SIZE),
        filename: SETUP.into(),
    };
    crate::providers::fetch_at(&component, cache.join(SETUP), offline, transport)
}

#[derive(Debug)]
pub struct ProtonRuntime {
    pub name: String,
    pub root: PathBuf,
    pub prefix: PathBuf,
    pub source: &'static str,
    pub needs_prefix_init: bool,
}

pub fn find_proton(game: &Game, steam_root: Option<&Path>, home: &Path) -> Option<ProtonRuntime> {
    find_proton_in(
        game,
        steam_root,
        home,
        &[
            Path::new("/usr/share/steam/compatibilitytools.d"),
            Path::new("/usr/lib/steam/compatibilitytools.d"),
        ],
    )
}

fn find_proton_in(
    game: &Game,
    steam_root: Option<&Path>,
    home: &Path,
    system: &[&Path],
) -> Option<ProtonRuntime> {
    let prefix = game.proton_prefix.as_ref()?;
    let mut roots: Vec<_> = system.iter().map(|&p| (p.to_owned(), "system")).collect();
    if let Some(root) = steam_root {
        roots.push((root.join("compatibilitytools.d"), "user"));
        roots.push((root.join("steamapps/common"), "valve"));
    } else {
        for base in [".local/share/Steam", ".steam/steam", ".steam/root"] {
            roots.push((home.join(base).join("compatibilitytools.d"), "user"));
        }
        for base in [".local/share/Steam", ".steam/steam"] {
            roots.push((home.join(base).join("steamapps/common"), "valve"));
        }
    }
    let mut candidates = vec![];
    for (root, source) in roots {
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if (source != "valve" || name.starts_with("Proton"))
                && entry.path().join("proton").is_file()
            {
                candidates.push((name, entry.path(), source));
            }
        }
    }
    let recorded = game
        .proton_tool
        .as_deref()
        .and_then(|recorded| candidates.iter().position(|(name, _, _)| name == recorded));
    let index = recorded.or_else(|| {
        candidates
            .iter()
            .enumerate()
            .min_by_key(|(_, (name, _, _))| (!name.starts_with("proton-"), name))
            .map(|(i, _)| i)
    })?;
    let (name, root, source) = candidates.swap_remove(index);
    Some(ProtonRuntime {
        name,
        root,
        prefix: prefix.clone(),
        source,
        needs_prefix_init: recorded.is_none(),
    })
}

/// Pick the actual ReShade target when a game ships duplicate executable names.
/// Keep every candidate in the game root so preview and future journal writes
/// use the same boundary. Outside-root and symlinked candidates are not selected.
fn resolve_executable(game: &Game) -> Option<PathBuf> {
    let root = game.install_dir.canonicalize().ok()?;
    let launch = game.launch_exe.as_ref()?;
    let relative = launch.strip_prefix(&game.install_dir).ok()?;
    let primary = launch.canonicalize().ok()?;
    if root.join(relative) != primary {
        return None;
    }
    if !primary.starts_with(&root) || !primary.is_file() {
        return None;
    }
    let name = primary.file_name()?;
    if !name.eq_ignore_ascii_case("win64shipping.exe") {
        return Some(primary);
    }

    // Legacy scoring: selected launch folder, binary size, and engine layout.
    // Traverse sorted directories for deterministic ties; bound the walk before
    // considering sizes, not after collecting an entire game tree.
    let mut directories = vec![root.clone()];
    let mut best = (
        score_executable(game, &root, &primary, true, primary.metadata().ok()?.len()),
        primary.clone(),
    );
    let mut visited = 0;
    for depth in 0..=3 {
        let mut next = Vec::new();
        for directory in directories {
            let candidate = directory.join(name);
            if let Ok(metadata) = candidate.symlink_metadata() {
                if metadata.is_file() {
                    let score = score_executable(
                        game,
                        &root,
                        &candidate,
                        candidate == primary,
                        metadata.len(),
                    );
                    if score > best.0 {
                        best = (score, candidate);
                    }
                }
            }
            if depth == 3 {
                continue;
            }
            if let Ok(entries) = fs::read_dir(directory) {
                for entry in entries {
                    visited += 1;
                    if visited > 4096 {
                        return Some(primary);
                    }
                    if let Ok(entry) = entry {
                        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                            next.push(entry.path());
                        }
                    }
                }
            }
        }
        next.sort();
        directories = next;
    }
    Some(best.1)
}

fn score_executable(game: &Game, root: &Path, exe: &Path, primary: bool, bytes: u64) -> i64 {
    let directory = exe.parent().expect("absolute executable path");
    let mut score = (bytes / (1024 * 1024)).min(5000) as i64;
    if primary {
        score += 100;
    }
    if game.proton_prefix.is_some()
        && directory
            .parent()
            .and_then(Path::parent)
            .is_some_and(|p| p.starts_with(root) && p.join("Engine").is_dir())
    {
        score -= 400;
    }
    if directory.file_name().is_some_and(|name| name == "Win64")
        && directory
            .parent()
            .is_some_and(|parent| parent.join("Binaries").is_dir())
    {
        score += 20;
    }
    score
}

static MESSAGES: LazyLock<HashMap<String, HashMap<String, String>>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("reshade_messages.json"))
        .expect("valid embedded ReShade catalogue")
});

pub fn plan(
    game: &Game,
    runtime: Option<&ProtonRuntime>,
    nested: bool,
    chinese: bool,
) -> RoutePlan {
    use Severity::{Blocker, Ok as Ready, Warning};
    let tr = |key: &str| &MESSAGES[if chinese { "zh" } else { "en" }][format!("rh.{key}").as_str()];
    let t = |key, args: &[(&str, &str)]| bridge::render(tr(key), args);
    let mut plan = RoutePlan {
        route: "reshade".into(),
        title: t(
            if nested { "title.nested" } else { "title.full" },
            &[("version", VERSION)],
        ),
        game: game.name.clone(),
        game_dir: game.install_dir.clone(),
        summary: tr("summary").into(),
        manual_steps: vec![tr("manual.overlay").into(), tr("manual.check_log").into()],
        ..RoutePlan::default()
    };
    let mut check = |key, severity, detail, fix| {
        plan.checks.push(Check {
            name: tr(key).into(),
            severity,
            detail,
            fix,
        })
    };
    let target = resolve_executable(game);
    let exe = target.as_deref();
    if let Some(exe) = exe {
        check("check.launch_exe", Ready, exe.display().to_string(), None);
    } else {
        check(
            "check.launch_exe",
            Blocker,
            tr("check.launch_exe.block_detail").into(),
            Some(tr("check.launch_exe.fix").into()),
        );
    }
    if let Some(runtime) = runtime {
        let state = if chinese {
            "使用临时前缀"
        } else {
            "uses a temporary prefix"
        };
        check(
            "check.proton",
            Ready,
            t(
                "proton.describe",
                &[
                    ("name", &runtime.name),
                    ("source", runtime.source),
                    ("state", state),
                ],
            ),
            None,
        );
        check(
            "check.prefix",
            Ready,
            if chinese { "安装器在临时 Proton 前缀中运行，不会创建或修改游戏的前缀。" }
            else { "Setup runs in a temporary Proton prefix without creating or changing the game's prefix." }.into(),
            None,
        );
    } else {
        check(
            "check.proton",
            Blocker,
            tr("check.proton.block_detail").into(),
            Some(tr("check.proton.fix").into()),
        );
    }
    let dir = exe.and_then(Path::parent);
    let existing_reshade =
        dir.is_some_and(|path| matches!(bridge::has_reshade_proxy(path), Ok(true)));
    let incompatible_proxy = !existing_reshade && dir.is_some_and(|path| {
        !matches!(path.join(bridge::PROXY).symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound)
    });
    if incompatible_proxy {
        check(
            "check.reshade",
            Blocker,
            if chinese {
                "无法确认现有 DXGI 代理是 ReShade。"
            } else {
                "The existing DXGI proxy cannot be identified as ReShade."
            }
            .into(),
            None,
        );
    } else if existing_reshade {
        check(
            "check.reshade",
            Ready,
            tr("check.reshade.ok_detail").into(),
            None,
        );
    } else {
        check(
            "check.reshade",
            Warning,
            tr("check.reshade.warn_detail").into(),
            Some(t("check.reshade.warn_fix", &[("version", VERSION)])),
        );
    }
    match game.rendering_api {
        Some("Vulkan") => check(
            "check.api",
            Blocker,
            tr("check.api.vulkan_detail").into(),
            Some(tr("check.api.vulkan_fix").into()),
        ),
        api if !matches!(api, Some("DirectX 11" | "DirectX 12")) => check(
            "check.api",
            Blocker,
            api.unwrap_or(tr("unknown")).into(),
            Some(tr("check.api.other_fix").into()),
        ),
        api => check(
            "check.api",
            Ready,
            t(
                "check.api.ok_detail",
                &[("api", api.unwrap_or(tr("unknown")))],
            ),
            None,
        ),
    }
    if game.bitness != Some(64) {
        plan.checks.push(Check {
            name: if chinese {
                "可执行文件架构"
            } else {
                "Executable architecture"
            }
            .into(),
            severity: Blocker,
            detail: if chinese {
                "需要确认游戏使用 64 位可执行文件。"
            } else {
                "A confirmed 64-bit game executable is required."
            }
            .into(),
            fix: None,
        });
    }
    let anti_cheat = crate::anticheat::detect(game);
    if !anti_cheat.permits_install() {
        plan.checks.push(Check {
            name: if chinese {
                "反作弊检查"
            } else {
                "Anti-cheat inspection"
            }
            .into(),
            severity: Blocker,
            detail: if anti_cheat.products.is_empty() {
                if chinese {
                    "检查未完成。"
                } else {
                    "Inspection did not complete."
                }
                .into()
            } else {
                anti_cheat.products.join(", ")
            },
            fix: None,
        });
    }
    if let (Some(exe), Some(dir)) = (exe, dir) {
        for (name, reason) in [
            (bridge::PROXY, "action.proxy_reason"),
            ("ReShade.ini", "action.ini_reason"),
        ] {
            plan.actions.push(Action {
                kind: ActionKind::Write,
                destination: dir.join(name).display().to_string(),
                source: Some(format!("ReShade {VERSION} {name}")),
                reason: tr(reason).into(),
                optional: false,
            });
        }
        let target = format!("Z:{}", exe.to_string_lossy().replace('/', "\\"));
        let tool = runtime.map_or_else(
            || tr("proton.placeholder").as_str(),
            |value| value.name.as_str(),
        );
        plan.actions.push(Action {
            kind: ActionKind::Note,
            destination: t(
                "action.run_installer",
                &[("version", VERSION), ("target", &target), ("runtime", tool)],
            )
            .replace("ReShade_Setup_6.8.0.exe", SETUP),
            source: None,
            reason: tr("action.run_installer_reason").into(),
            optional: false,
        });
    }
    if let Some(dir) = dir {
        plan.actions.push(Action {
            kind: ActionKind::Write,
            destination: dir.join("reshade-shaders").display().to_string(),
            source: Some("ReShade EffectPackages.ini".into()),
            reason: if chinese {
                "从上游获取必需的效果包，与 ReShade 文件一同记录以便回滚。"
            } else {
                "Fetch required upstream effect packages and journal them with the ReShade files."
            }
            .into(),
            optional: false,
        });
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_refuses_bad_cached_or_downloaded_bytes() {
        let cache = tempfile::tempdir().unwrap();
        let target = cache.path().join(SETUP);
        fs::write(&target, b"old invalid cache").unwrap();
        let offline = fetch_setup::<&[u8]>(cache.path(), true, |_| panic!("offline transport"));
        assert!(offline.unwrap_err().to_string().contains("--skip-download"));
        let wrong_build = vec![0u8; SETUP_SIZE as usize];
        let wrong = fetch_setup(cache.path(), false, |url| {
            assert_eq!(
                url,
                "https://reshade.me/downloads/ReShade_Setup_6.8.0_Addon.exe"
            );
            Ok(wrong_build.as_slice())
        });
        assert_eq!(wrong.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(&target).unwrap(), b"old invalid cache");
    }

    #[test]
    fn ranks_shipping_copies_and_ignores_outside_root_symlinks() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("game");
        let stub = root.join("Engine/Binaries/Win64/win64shipping.exe");
        let real = root.join("Phoenix/Binaries/Win64/win64shipping.exe");
        let link = root.join("A/B/Win64/win64shipping.exe");
        for path in [&stub, &real, &link] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
        }
        fs::write(&stub, b"stub").unwrap();
        fs::File::create(&real)
            .unwrap()
            .set_len(700 * 1024 * 1024)
            .unwrap();
        let outside = temp.path().join("outside.exe");
        fs::File::create(&outside)
            .unwrap()
            .set_len(1000 * 1024 * 1024)
            .unwrap();
        symlink(outside, &link).unwrap();
        let mut game = Game {
            install_dir: root,
            launch_exe: Some(stub),
            ..Game::default()
        };
        assert_eq!(resolve_executable(&game), Some(real.clone()));
        let preview = plan(&game, None, false, false);
        assert_eq!(
            preview.actions[0].destination,
            real.parent()
                .unwrap()
                .join("dxgi.dll")
                .display()
                .to_string()
        );
        game.launch_exe = Some(link);
        assert!(resolve_executable(&game).is_none());
    }

    #[test]
    fn selects_recorded_runtime_without_consulting_another_users_steam() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let steam = home.join("selected-steam");
        let add_tool = |root: PathBuf| {
            fs::create_dir_all(&root).unwrap();
            fs::write(root.join("proton"), []).unwrap();
        };
        add_tool(home.join(".local/share/Steam/compatibilitytools.d/proton-unrelated"));
        let mut game = Game {
            proton_prefix: Some(home.join("pfx")),
            ..Game::default()
        };
        assert!(find_proton_in(&game, Some(&steam), home, &[]).is_none());
        add_tool(steam.join("compatibilitytools.d/proton-custom"));
        add_tool(steam.join("steamapps/common/Proton 9"));
        let guessed = find_proton_in(&game, Some(&steam), home, &[]).unwrap();
        assert_eq!(guessed.name, "proton-custom");
        assert!(guessed.needs_prefix_init);
        game.proton_tool = Some("Proton 9".into());
        let recorded = find_proton_in(&game, Some(&steam), home, &[]).unwrap();
        assert_eq!(recorded.name, "Proton 9");
        assert_eq!(recorded.source, "valve");
        assert!(!recorded.needs_prefix_init);
    }
}
