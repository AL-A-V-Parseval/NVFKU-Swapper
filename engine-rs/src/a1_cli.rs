//! CLI boundary for installing A1. ReShade installation is separate.
use crate::a2_cli::{refused, InstallArgs};
use nvfku::{bridge, library, model, plan::Severity, steamconfig, transport};
use serde_json::json;
use std::{error::Error, io, path::Path, process::ExitCode};

pub(crate) fn run(
    state: &Path,
    home: &Path,
    steam_root: Option<&Path>,
    selector: &str,
    chinese: bool,
    json_output: bool,
    args: InstallArgs,
) -> Result<ExitCode, Box<dyn Error>> {
    let Some(game) = library::resolve(steam_root, state, home, selector) else {
        let error = format!("no game matching {selector:?}");
        if json_output {
            println!("{}", json!({"ok": false, "error": error}));
        } else {
            eprintln!("{error}");
        }
        return Ok(ExitCode::from(1));
    };
    let cache = state.join("cache");
    let candidates =
        model::discover(&cache, &game, model::mounts(home)).map_err(|error| error.to_string());
    let proc_root = args
        .proc_root
        .or_else(|| std::env::var_os("NVFKU_PROC_ROOT").map(std::path::PathBuf::from));
    let steam = steam_root
        .ok_or_else(|| "Steam root not found".to_owned())
        .and_then(|root| {
            steamconfig::inspect(
                root,
                proc_root.as_deref().unwrap_or(Path::new("/proc")),
                &game.appid,
            )
            .map_err(|error| error.to_string())
        });
    let plan = bridge::plan(
        &game,
        candidates.as_deref().map_err(String::as_str),
        steam.as_ref().map_err(String::as_str),
        chinese,
    );
    if !json_output {
        println!("{}\n", plan.render());
    }
    if !plan.viable() {
        let checks: Vec<_> = plan
            .checks
            .iter()
            .filter(|check| check.severity == Severity::Blocker)
            .collect();
        let reason = if checks.is_empty() {
            "the route is blocked".into()
        } else {
            checks
                .iter()
                .map(|check| format!("{}: {}", check.name, check.detail))
                .collect::<Vec<_>>()
                .join("; ")
        };
        let blockers = checks
            .iter()
            .map(|check| json!({"name": check.name, "detail": check.detail, "fix": check.fix}))
            .collect();
        return Ok(refused(&plan, json_output, &reason, Some(blockers)));
    }
    if !args.yes {
        if json_output {
            println!(
                "{}",
                json!({"ok": false, "needs_confirmation": true, "plan": plan})
            );
        } else {
            eprintln!(
                "this would change files in the game directory.\nre-run with --yes to apply."
            );
        }
        return Ok(ExitCode::from(3));
    }
    let progress = |line: &str| {
        if json_output {
            eprintln!("{line}")
        } else {
            println!("{line}")
        }
    };
    let apply = || -> Result<_, Box<dyn Error>> {
        let approved = if game.source == "steam" {
            let observed = steam.as_ref().map_err(String::as_str)?;
            if observed.running() {
                return Err("Steam is running; exit Steam completely before installing A1".into());
            }
            if let Some(error) = &observed.config_error {
                return Err(format!("A1 requires readable Steam launch options: {error}").into());
            }
            let root = steam_root.ok_or("Steam root not found")?;
            Some((root, observed))
        } else {
            None
        };
        let components = bridge::acquire(
            &cache,
            args.skip_download,
            !args.no_upstream_verify,
            |url| {
                transport::Http::new()
                    .map_err(io::Error::other)?
                    .artifact(url)
            },
            progress,
        )?;
        let components: Vec<_> = components
            .iter()
            .map(bridge::AcquiredComponent::verified)
            .collect();
        bridge::install_local(state, &game, approved, &components, &candidates?, progress)
            .map_err(Into::into)
    };
    match apply() {
        Ok(result) => {
            if json_output {
                println!("{}", json!({"ok": true, "plan": plan, "result": result}));
            } else {
                println!(
                    "\nInstalled A1 for {} · backup {}",
                    result.game, result.journal_id
                );
                for line in result
                    .verified
                    .iter()
                    .chain(&result.notes)
                    .chain(&result.warnings)
                    .chain(&result.manual_steps)
                {
                    println!("  {line}");
                }
                println!("  {}", result.launch_options);
            }
            Ok(ExitCode::SUCCESS)
        }
        Err(error) => Ok(refused(&plan, json_output, &error.to_string(), None)),
    }
}
