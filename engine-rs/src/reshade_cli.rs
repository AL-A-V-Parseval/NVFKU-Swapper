//! Standalone ReShade preview and installation command.
use nvfku::{library, plan::Severity, reshade, transport};
use serde_json::json;
use std::{error::Error, io, path::Path, process::ExitCode};

pub(crate) fn run(
    state: &Path,
    home: &Path,
    steam_root: Option<&Path>,
    selector: &str,
    chinese: bool,
    json_output: bool,
    yes: bool,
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
    let runtime = reshade::find_proton(&game, steam_root, home);
    let plan = reshade::plan(&game, runtime.as_ref(), false, chinese);
    if !yes {
        if json_output {
            println!(
                "{}",
                json!({"ok": true, "needs_confirmation": true, "plan": plan})
            );
        } else {
            println!("{}", plan.render());
            if plan.viable() {
                println!("\nRe-run with --yes to install.");
            }
        }
        return Ok(if plan.viable() {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(2)
        });
    }
    let apply = || -> Result<_, Box<dyn Error>> {
        if !plan.viable() {
            let blockers = plan
                .checks
                .iter()
                .filter(|check| check.severity == Severity::Blocker)
                .map(|check| format!("{}: {}", check.name, check.detail))
                .collect::<Vec<_>>()
                .join("; ");
            return Err(format!("ReShade preflight refused installation: {blockers}").into());
        }
        let runtime = runtime.as_ref().ok_or("Proton runtime not found")?;
        let steam_root = steam_root.ok_or("Steam root not found")?.canonicalize()?;
        let http = transport::Http::new().map_err(io::Error::other)?;
        let setup = reshade::fetch_setup(&state.join("cache"), false, |url| http.artifact(url))?;
        let effects = reshade::fetch_effects(|url| http.artifact(url))?;
        Ok(reshade::install_staged(
            state,
            &game,
            plan.manual_steps.clone(),
            &effects,
            |target, update| reshade::run_setup(runtime, &steam_root, &setup, target, update),
        )?)
    };
    match apply() {
        Ok(result) => {
            if json_output {
                println!("{}", json!({"ok": true, "plan": plan, "result": result}));
            } else {
                println!("Installed ReShade for {}", result.game);
                if let Some(id) = result.journal_id {
                    println!("Rollback journal: {id}");
                }
                for line in result
                    .verified
                    .iter()
                    .chain(&result.notes)
                    .chain(&result.manual_steps)
                {
                    println!("  {line}");
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Err(error) => {
            if json_output {
                println!(
                    "{}",
                    json!({"ok": false, "refused": error.to_string(), "plan": plan})
                );
            } else {
                eprintln!("refused: {error}");
            }
            Ok(ExitCode::from(1))
        }
    }
}
