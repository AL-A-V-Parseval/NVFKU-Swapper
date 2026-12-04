//! CLI boundary for the Rust OptiScaler route.
use nvfku::{
    library, model, optiscaler,
    plan::{RoutePlan, Severity},
    profile, providers, rolling, transport,
};
use serde_json::{json, Value};
use std::{
    error::Error,
    io,
    path::Path,
    process::ExitCode,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(clap::Args)]
pub(crate) struct InstallArgs {
    #[arg(long)]
    pub(crate) yes: bool,
    #[arg(long, allow_negative_numbers = true)]
    working_scale: Option<i64>,
    #[arg(long)]
    pub(crate) skip_download: bool,
    #[arg(long)]
    pub(crate) no_upstream_verify: bool,
    /// Legacy compatibility flag; install ReShade separately with `nvfku reshade`.
    #[arg(long = "with-reshade")]
    _with_reshade: bool,
    /// Override the process inventory for A1 preflight only (or set NVFKU_PROC_ROOT).
    #[arg(long)]
    pub(crate) proc_root: Option<std::path::PathBuf>,
}

pub(crate) fn component(cache: &Path, offline: bool) -> Result<providers::Component, String> {
    let mut resolver = rolling::Resolver::new(cache);
    if offline {
        resolver.cached("optiscaler", None)
    } else {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_secs_f64();
        resolver.resolve("optiscaler", None, now, |url| {
            transport::Http::new()?.github_json(url)
        })
    }
    .map_err(|error| error.to_string())
}

pub(crate) fn run(
    state: &Path,
    home: &Path,
    steam: Option<&Path>,
    game: &str,
    chinese: bool,
    json_output: bool,
    args: InstallArgs,
) -> Result<ExitCode, Box<dyn Error>> {
    let Some(game) = library::resolve(steam, state, home, game) else {
        let error = format!("no game matching {game:?}");
        if json_output {
            println!("{}", json!({"ok": false, "error": error}));
        } else {
            eprintln!("{error}");
        }
        return Ok(ExitCode::from(1));
    };
    let cache = state.join("cache");
    let offline = args.skip_download;
    let component = component(&cache, offline);
    let candidates =
        model::discover(&cache, &game, model::mounts(home)).map_err(|error| error.to_string());
    let profile = profile::read(state, &format!("steam-{}", game.appid), "a2")?;
    let plan = optiscaler::plan(
        &game,
        component.as_ref().map_err(String::as_str),
        candidates.as_deref().map_err(String::as_str),
        profile.get("proxy_name").and_then(Value::as_str),
        profile.get("installed_proxy_name").and_then(Value::as_str),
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
            "the route is blocked".to_owned()
        } else {
            checks
                .iter()
                .map(|check| format!("{}: {}", check.name, check.detail))
                .collect::<Vec<_>>()
                .join("; ")
        };
        let blockers: Vec<_> = checks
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
    let apply = || -> Result<_, Box<dyn Error>> {
        let scale = args
            .working_scale
            .or_else(|| profile.get("working_scale").and_then(Value::as_i64));
        if let Some(scale) = scale.filter(|scale| !(25..=100).contains(scale)) {
            return Err(format!("working_scale must be between 25 and 100, got {scale}").into());
        }
        let component = component?;
        let archive = providers::fetch(&component, &cache, offline, |url| {
            transport::Http::new()
                .map_err(io::Error::other)?
                .artifact(url)
        })?;
        optiscaler::install_local(
            state,
            &game,
            &archive,
            &component.version,
            &candidates?,
            args.working_scale,
            |line| {
                if json_output {
                    eprintln!("{line}");
                } else {
                    println!("{line}");
                }
            },
        )
        .map_err(Into::into)
    };
    match apply() {
        Ok(result) => {
            if json_output {
                println!("{}", json!({"ok": true, "plan": plan, "result": result}));
            } else {
                println!(
                    "\nInstalled A2 for {} · backup {}",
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

pub(crate) fn refused(
    plan: &RoutePlan,
    json_output: bool,
    reason: &str,
    blockers: Option<Vec<Value>>,
) -> ExitCode {
    if json_output {
        let mut payload = json!({"ok": false, "refused": reason, "plan": plan});
        if let Some(blockers) = blockers {
            payload["blockers"] = json!(blockers);
        }
        println!("{payload}");
    } else {
        eprintln!("install refused: {reason}");
    }
    ExitCode::from(2)
}
