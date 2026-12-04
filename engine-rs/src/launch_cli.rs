use crate::{a2_cli, PlanRoute};
use clap::Args;
use nvfku::{bridge, library, model, optiscaler, profile, steamconfig};
use serde_json::json;
use std::{
    io,
    path::{Path, PathBuf},
    process::ExitCode,
};

#[derive(Args)]
pub(crate) struct Options {
    #[arg(long)]
    route: Option<PlanRoute>,
    #[arg(long, allow_hyphen_values = true)]
    value: Option<String>,
    #[arg(long)]
    clear: bool,
    #[arg(long)]
    dry_run: bool,
    #[arg(long)]
    config: Option<PathBuf>,
}

pub(crate) fn run(
    state: &Path,
    home: &Path,
    steam: Option<&Path>,
    selector: &str,
    chinese: bool,
    json_output: bool,
    options: Options,
) -> ExitCode {
    let Some(game) = library::resolve(steam, state, home, selector) else {
        let message = format!("no game matching {selector:?}");
        if json_output {
            println!("{}", json!({"ok": false, "error": message}));
        } else {
            eprintln!("{message}");
        }
        return ExitCode::from(1);
    };
    let config = options.config.as_deref();
    let result = (|| -> io::Result<()> {
        if game.source != "steam" {
            return Err(io::Error::other("launch options require a Steam game"));
        }
        if !options.clear && options.value.is_none() && options.route.is_none() {
            let current = steamconfig::inspect_options(steam, config, &game.appid)?;
            if json_output {
                println!(
                    "{}",
                    json!({"appid": game.appid, "game": game.name, "config": current.config,
                    "launch_options": current.current, "steam_running": current.running()})
                );
            } else {
                println!(
                    "{} (appid {})\n  config: {}\n  current: {}",
                    game.name,
                    game.appid,
                    current
                        .config
                        .as_deref()
                        .expect("resolved config")
                        .display(),
                    current.current.as_deref().unwrap_or("(none)")
                );
                if current.running() {
                    println!("Steam is running: writing is refused until it is closed.");
                }
            }
            return Ok(());
        }
        let value = if options.clear {
            None
        } else if options.value.is_some() {
            options.value
        } else {
            match options.route.expect("route selected") {
                PlanRoute::A1 => Some(bridge::launch_options(&game, chinese).0),
                PlanRoute::A2 => {
                    let cache = state.join("cache");
                    let candidates = model::discover(&cache, &game, model::mounts(home))
                        .map_err(|e| e.to_string());
                    let component = a2_cli::component(&cache, false);
                    let data = profile::read(state, &format!("steam-{}", game.appid), "a2")?;
                    optiscaler::plan(
                        &game,
                        component.as_ref().map_err(String::as_str),
                        candidates.as_deref().map_err(String::as_str),
                        data.get("proxy_name").and_then(serde_json::Value::as_str),
                        data.get("installed_proxy_name")
                            .and_then(serde_json::Value::as_str),
                        chinese,
                    )
                    .launch_options
                }
            }
            .filter(|v| !v.is_empty())
            .map(Some)
            .ok_or_else(|| io::Error::other("selected route produces no launch options"))?
        };
        let result = steamconfig::write_options(
            state,
            steam,
            config,
            &game.appid,
            value.as_deref(),
            options.dry_run,
        )?;
        if json_output {
            let mut payload = serde_json::to_value(&result)?;
            payload["ok"] = json!(true);
            payload["appid"] = json!(game.appid);
            payload["game"] = json!(game.name);
            println!("{payload}");
        } else {
            println!(
                "{}: {}\n  config: {}",
                game.name,
                result.value,
                result.config.display()
            );
            if let Some(backup) = result.backup {
                println!("  backup: {}", backup.display());
            }
            for note in result.notes {
                println!("  {note}");
            }
        }
        Ok(())
    })();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            if json_output {
                println!(
                    "{}",
                    json!({"ok": false, "refused": error.to_string(), "appid": game.appid})
                );
            } else {
                eprintln!("refused: {error}");
            }
            ExitCode::from(2)
        }
    }
}
