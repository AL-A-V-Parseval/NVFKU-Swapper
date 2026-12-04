use nvfku::journal;
mod a1_cli;
mod a2_cli;
mod artwork_cli;
mod launch_cli;
mod mirror_cli;
mod reshade_cli;
mod settings;
mod state;

use clap::{Parser, Subcommand, ValueEnum};
use serde_json::json;
use std::error::Error;
use std::io;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Clone, Copy, Debug, ValueEnum)]
enum OutputLanguage {
    En,
    Zh,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum PlanRoute {
    A1,
    A2,
}

#[derive(Parser)]
#[command(
    name = "nvfku",
    version,
    about = "Community DLSS 5 routes for Linux/Proton games."
)]
struct Cli {
    #[arg(long)]
    json: bool,
    #[arg(long, value_enum, default_value = "en")]
    language: OutputLanguage,
    #[arg(long)]
    state_dir: Option<PathBuf>,
    #[arg(long)]
    steam_root: Option<PathBuf>,
    #[arg(short, long)]
    verbose: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show or change persisted settings.
    Settings(settings::Patch),
    /// List existing install journals.
    Backups { game: Option<String> },
    /// Roll back an install journal.
    Rollback { journal_id: String },
    /// List Steam and manually registered games.
    Scan {
        #[arg(long)]
        filter: Option<String>,
        #[arg(long)]
        routable: bool,
    },
    /// Show component versions and hashes.
    Providers {
        #[arg(long)]
        resolve: bool,
    },
    /// List, verify, or cache known model builds.
    Model {
        /// Place the pinned model beside this game's executable.
        game: Option<String>,
        #[arg(long)]
        list: bool,
        #[arg(long)]
        verify: Option<String>,
        #[arg(long)]
        fetch: bool,
        #[arg(long)]
        mirror_status: bool,
        #[arg(long)]
        mirror_sync: bool,
        #[arg(long)]
        mirror_prune: bool,
        #[arg(long = "json")]
        model_json: bool,
    },
    /// Preview the A1 and A2 routes, or only the selected route.
    Plan {
        game: String,
        route: Option<PlanRoute>,
        #[arg(long)]
        with_reshade: bool,
    },
    /// Install the selected route with a rollback journal.
    Install {
        game: String,
        route: PlanRoute,
        #[command(flatten)]
        args: a2_cli::InstallArgs,
    },
    /// Preview or install the ReShade DXGI prerequisite.
    Reshade {
        game: String,
        #[arg(long)]
        yes: bool,
    },
    /// Fetch Steam covers or list cached artwork without accessing the network.
    Artwork(artwork_cli::Options),
    /// Show or change a game's Steam launch options.
    LaunchOptions {
        game: String,
        #[command(flatten)]
        options: launch_cli::Options,
    },
    /// Show discovery evidence for one game.
    Show { game: String },
    /// Register, unregister or list manually added game folders.
    Games {
        folder: Option<String>,
        #[arg(long)]
        list: bool,
        #[arg(long)]
        remove: bool,
    },
}

fn execute(cli: Cli) -> Result<ExitCode, Box<dyn Error>> {
    use nvfku::library;
    let home = std::env::home_dir().ok_or("could not determine the home directory")?;
    let state = cli
        .state_dir
        .unwrap_or_else(|| home.join(".local/share/nvfku"));
    state::migrate_legacy(&home, &state).map_err(|error| {
        format!(
            "cannot merge legacy state into {}: {error}",
            state.display()
        )
    })?;
    let steam_root = || -> Result<_, Box<dyn Error>> {
        if cli.steam_root.is_some() {
            return Ok(cli.steam_root);
        }
        let configured = settings::steam_root(&state)?;
        Ok(if configured.is_empty() {
            library::discover_steam(&home)
        } else {
            Some(library::expand_home(&configured, &home))
        })
    };
    match cli.command {
        Command::Plan {
            game,
            route,
            with_reshade: _, // The legacy JSON always includes A1's prerequisite.
        } => {
            use nvfku::{bridge, model, optiscaler, profile, reshade, steamconfig};
            use std::path::Path;
            let root = steam_root()?;
            let Some(game) = library::resolve(root.as_deref(), &state, &home, &game) else {
                eprintln!("no game matching {game:?}");
                return Ok(ExitCode::from(1));
            };
            let cache = state.join("cache");
            let candidates =
                model::discover(&cache, &game, model::mounts(&home)).map_err(|e| e.to_string());
            let candidates = candidates.as_deref().map_err(String::as_str);
            let chinese = matches!(cli.language, OutputLanguage::Zh);
            let mut plans = Vec::with_capacity(2);
            if !matches!(route, Some(PlanRoute::A2)) {
                let steam = root
                    .as_deref()
                    .ok_or_else(|| "Steam root not found".to_owned())
                    .and_then(|root| {
                        steamconfig::inspect(root, Path::new("/proc"), &game.appid)
                            .map_err(|e| e.to_string())
                    });
                let mut a1 = bridge::plan(
                    &game,
                    candidates,
                    steam.as_ref().map_err(String::as_str),
                    chinese,
                );
                let runtime = reshade::find_proton(&game, root.as_deref(), &home);
                a1.prerequisite = Some(Box::new(reshade::plan(
                    &game,
                    runtime.as_ref(),
                    true,
                    chinese,
                )));
                plans.push(a1);
            }
            if !matches!(route, Some(PlanRoute::A1)) {
                let component = a2_cli::component(&cache, false);
                let profile = profile::read(&state, &format!("steam-{}", game.appid), "a2")?;
                plans.push(optiscaler::plan(
                    &game,
                    component.as_ref().map_err(String::as_str),
                    candidates,
                    profile
                        .get("proxy_name")
                        .and_then(serde_json::Value::as_str),
                    profile
                        .get("installed_proxy_name")
                        .and_then(serde_json::Value::as_str),
                    chinese,
                ));
            }
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&plans)?);
            } else {
                for plan in &plans {
                    println!("{}\n", plan.render());
                }
            }
            return Ok(if plans.iter().all(nvfku::plan::RoutePlan::viable) {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            });
        }
        Command::Install { game, route, args } => {
            let run = match route {
                PlanRoute::A1 => a1_cli::run,
                PlanRoute::A2 => a2_cli::run,
            };
            return run(
                &state,
                &home,
                steam_root()?.as_deref(),
                &game,
                matches!(cli.language, OutputLanguage::Zh),
                cli.json,
                args,
            );
        }
        Command::LaunchOptions { game, options } => {
            return Ok(launch_cli::run(
                &state,
                &home,
                steam_root()?.as_deref(),
                &game,
                matches!(cli.language, OutputLanguage::Zh),
                cli.json,
                options,
            ));
        }
        Command::Reshade { game, yes } => {
            return reshade_cli::run(
                &state,
                &home,
                steam_root()?.as_deref(),
                &game,
                matches!(cli.language, OutputLanguage::Zh),
                cli.json,
                yes,
            );
        }
        Command::Rollback { journal_id } => {
            let result = steam_root().and_then(|root| {
                journal::rollback(&state, &journal_id, root.as_deref()).map_err(Into::into)
            });
            let report = match result {
                Ok(report) => report,
                Err(error) => {
                    if !cli.json {
                        eprintln!("rollback failed: {error}");
                    }
                    journal::Report::error(error.to_string())
                }
            };
            if cli.json {
                println!("{}", serde_json::to_string(&report)?);
            } else {
                for line in &report.report {
                    println!("{line}");
                }
            }
            return Ok(if report.ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            });
        }
        Command::Model {
            game,
            list,
            verify,
            fetch,
            mirror_status,
            mirror_sync,
            mirror_prune,
            model_json,
        } => {
            use mirror_cli::Action;
            use nvfku::weights;
            let json_output = cli.json || model_json;
            let game = game.filter(|selector| !selector.is_empty());
            if let Some(action) = [
                (mirror_status, Action::Status),
                (mirror_sync, Action::Sync),
                (mirror_prune, Action::Prune),
            ]
            .into_iter()
            .find_map(|(enabled, action)| enabled.then_some(action))
            {
                return Ok(mirror_cli::run(action, &state, json_output));
            }
            if let Some(path) = verify.filter(|path| !path.is_empty()) {
                let target = library::expand_home(&path, &home);
                if !target.is_file() {
                    eprintln!("no such file: {}", target.display());
                    return Ok(ExitCode::from(1));
                }
                let info = weights::inspect(&target)?;
                if json_output {
                    serde_json::to_writer_pretty(io::stdout().lock(), &info)?;
                    println!();
                } else {
                    println!(
                        "{}\n  size    {} bytes\n  sha256  {}",
                        target.display(),
                        info.size,
                        info.sha256
                    );
                    match (info.label, info.source, info.note) {
                        (Some(label), Some(source), Some(note)) => println!(
                            "  build   {label}\n  source  {source}\n  tested  {} — {note}",
                            if info.tested { "yes" } else { "no" }
                        ),
                        _ => println!("  build   not one this tool knows"),
                    }
                }
            } else if list || (!fetch && game.is_none()) {
                if json_output {
                    serde_json::to_writer_pretty(
                        io::stdout().lock(),
                        &json!({"builds": weights::BUILDS}),
                    )?;
                    println!();
                } else {
                    println!("Known builds of nvngx_dlssnr.dll\n");
                    for build in weights::BUILDS {
                        let mark = if build.tested {
                            "tested stable"
                        } else {
                            "             "
                        };
                        println!(
                            "  {}  [{mark}]  {}\n      source  {}",
                            &build.sha256[..16],
                            build.label,
                            build.source
                        );
                        if let Some(url) = build.url {
                            println!("      get it  NVIDIA-signed, {url}\n");
                        } else {
                            println!("      note    {}\n", build.note);
                        }
                    }
                    println!("  The pinned download is a community mirror of NVIDIA's own signed\n  runtime, not an NVIDIA download. Its digest is checked on arrival.");
                }
            } else {
                let game = if let Some(needle) = game.filter(|_| !fetch) {
                    let root = steam_root()?;
                    let Some(game) = library::resolve(root.as_deref(), &state, &home, &needle)
                    else {
                        eprintln!("no game matching {needle:?}");
                        return Ok(ExitCode::from(1));
                    };
                    Some(game)
                } else {
                    None
                };
                let result = match &game {
                    Some(game) => weights::place(&state, game).map_err(|error| error.to_string()),
                    None => {
                        weights::download(&state.join("cache")).map_err(|error| error.to_string())
                    }
                };
                match result {
                    Ok(path) => {
                        let hash = weights::BUILDS[0].sha256;
                        if json_output {
                            let key = if game.is_some() { "placed" } else { "cached" };
                            println!("{}", json!({"ok": true, (key): path, "sha256": hash}));
                        } else if let Some(game) = &game {
                            println!(
                                "\nplaced the model beside {}:\n  {}\n  sha256 {hash}",
                                game.name,
                                path.display()
                            );
                        } else {
                            println!(
                                "\nverified and cached:\n  {}\n  sha256 {hash}",
                                path.display()
                            );
                        }
                    }
                    Err(error) => {
                        if json_output {
                            println!("{}", json!({"ok": false, "error": error.to_string()}));
                        } else {
                            eprintln!("model: {error}");
                        }
                        return Ok(ExitCode::from(2));
                    }
                }
            }
        }
        Command::Providers { resolve } => {
            let mut rows = nvfku::providers::catalogue();
            if resolve {
                let http = nvfku::transport::Http::new();
                let mut resolver = nvfku::rolling::Resolver::new(&state.join("cache"));
                for row in rows.iter_mut().filter(|row| row["pinned"] == false) {
                    let key = row["key"].as_str().expect("catalogue row has a key");
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)?
                        .as_secs_f64();
                    match resolver.resolve(key, None, now, |url| match &http {
                        Ok(http) => http.github_json(url),
                        Err(error) => Err(nvfku::rolling::LookupError::Other(error.to_string())),
                    }) {
                        Ok(component) => {
                            row["version"] = json!(component.version);
                            row["size"] = json!(component.size);
                            row["url"] = json!(component.url);
                        }
                        Err(error) => row["error"] = json!(error.to_string()),
                    }
                }
            }
            if cli.json {
                serde_json::to_writer_pretty(io::stdout().lock(), &rows)?;
                println!();
            } else {
                for row in rows {
                    let kind = if row["pinned"] == true {
                        "pinned "
                    } else {
                        "rolling"
                    };
                    let key = row["key"].as_str().unwrap_or_default();
                    let version = row["version"].as_str().unwrap_or_default();
                    let size = row["size"].as_u64().map_or_else(
                        || "?".into(),
                        |bytes| format!("{:.1} KiB", bytes as f64 / 1024.0),
                    );
                    println!("{kind}  {key:<30} {version:<20} {size:>10}");
                    if let Some(hash) = row["sha256"].as_str() {
                        println!("        sha256 {hash}");
                    }
                    if let Some(url) = row["url"].as_str() {
                        println!("        {url}");
                    }
                }
            }
        }
        Command::Settings(patch) => {
            let snapshot = settings::run(&state, patch)?;
            if cli.json {
                serde_json::to_writer_pretty(io::stdout().lock(), &snapshot)?;
                println!();
            } else {
                snapshot.display();
            }
        }
        Command::Backups { game } => {
            let game_dir = if let Some(needle) = game.filter(|needle| !needle.is_empty()) {
                let root = steam_root()?;
                let Some(game) = library::resolve(root.as_deref(), &state, &home, &needle) else {
                    eprintln!("no game matching {needle:?}");
                    return Ok(ExitCode::from(1));
                };
                Some(game.install_dir)
            } else {
                None
            };
            let entries = journal::list(&state, game_dir.as_deref())?;
            if cli.json {
                serde_json::to_writer_pretty(io::stdout().lock(), &entries)?;
                println!();
            } else if entries.is_empty() {
                println!("no journals");
            } else {
                for entry in entries {
                    entry.display();
                }
            }
        }
        Command::Games {
            folder,
            list,
            remove,
        } => {
            let file = state.join("added-games.json");
            if let Some(folder) = folder.filter(|_| !list) {
                let path = library::expand_home(&folder, &home);
                let result = if remove {
                    library::remove_folder(&state, &path).map(|removed| {
                        let message = if removed {
                            format!("removed {folder}")
                        } else {
                            format!("{folder} was not registered")
                        };
                        (
                            json!({"ok": removed, "removed": folder}),
                            message,
                            u8::from(!removed),
                        )
                    })
                } else {
                    library::add_folder(&state, path).map(|game| {
                        let message = format!("added {}\n  key:   {}\n  file:  {}", game.name, game.appid, file.display());
                        (json!({"ok": true, "key": game.appid, "name": game.name,
                            "install_dir": game.install_dir, "launch_exe": game.launch_exe,
                            "rendering_api": game.rendering_api, "bitness": game.bitness, "file": file}), message, 0)
                    })
                };
                return Ok(match result {
                    Ok((payload, message, code)) => {
                        if cli.json {
                            println!("{payload}");
                        } else {
                            println!("{message}");
                        }
                        ExitCode::from(code)
                    }
                    Err(error) => {
                        if cli.json {
                            println!("{}", json!({"ok": false, "error": error.to_string()}));
                        } else {
                            eprintln!("cannot update registered folders: {error}");
                        }
                        ExitCode::from(2)
                    }
                });
            }
            let folders = library::folder_paths(&state);
            if cli.json {
                println!("{}", json!({"folders": folders, "file": file}));
            } else {
                println!("registered folders ({}):", folders.len());
                for folder in folders {
                    let status = if std::path::Path::new(&folder).is_dir() {
                        "ok"
                    } else {
                        "MISSING"
                    };
                    println!("  [{status}] {folder}");
                }
            }
        }
        Command::Artwork(options) => {
            return Ok(artwork_cli::run(
                &state,
                &home,
                steam_root()?.as_deref(),
                cli.json,
                options,
            )?);
        }
        Command::Scan { filter, routable } => {
            let root = steam_root()?;
            let mut games = library::scan_cached(root.as_deref(), &state, &home);
            if let Some(needle) = filter
                .filter(|value| !value.is_empty())
                .map(|value| value.to_lowercase())
            {
                games.retain(|game| {
                    game.appid == needle || game.name.to_lowercase().contains(&needle)
                });
            }
            if routable {
                games.retain(library::routable);
            }
            if cli.json {
                serde_json::to_writer_pretty(io::stdout().lock(), &games)?;
                println!();
            } else if games.is_empty() {
                println!("no games found");
            } else {
                println!("{} games", games.len());
                println!(
                    "{:>8}  {:<38} {:<11} {:<5} {:<9} {:<20}",
                    "appid", "name", "api", "bits", "DLSS", "proton"
                );
                println!("{}", "-".repeat(100));
                for game in games {
                    let native = if game.native_dlss.is_empty() {
                        "-"
                    } else {
                        "DLSS"
                    };
                    let nr = if game.nvngx_dlssnr.is_empty() {
                        ""
                    } else {
                        "+NR"
                    };
                    println!(
                        "{:>8}  {:<38.38} {:<11} {:<5} {:<9} {:<20.20}",
                        game.appid,
                        game.name,
                        game.rendering_api.unwrap_or("?"),
                        game.bitness
                            .map_or_else(|| "?".into(), |bits| bits.to_string()),
                        format!("{native}{nr}"),
                        game.proton_tool.as_deref().unwrap_or("-")
                    );
                    if cli.verbose {
                        println!(
                            "          exe  {}",
                            game.launch_exe
                                .as_deref()
                                .map(|p| p.display().to_string())
                                .unwrap_or_default()
                        );
                        println!("          why  {}", game.api_evidence.join(", "));
                    }
                }
            }
        }
        Command::Show { game } => {
            let root = steam_root()?;
            let Some(game) = library::resolve(root.as_deref(), &state, &home, &game) else {
                eprintln!("no game matching {game:?}");
                return Ok(ExitCode::from(1));
            };
            if cli.json {
                serde_json::to_writer_pretty(io::stdout().lock(), &game)?;
                println!();
            } else {
                println!("{}  (appid {})", game.name, game.appid);
                println!("  install dir   {}", game.install_dir.display());
                println!(
                    "  launch exe    {}",
                    game.launch_exe
                        .as_deref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default()
                );
                println!(
                    "  rendering API {}",
                    game.rendering_api.unwrap_or("unknown")
                );
                println!(
                    "  bitness       {}",
                    game.bitness
                        .map_or_else(|| "unknown".into(), |bits| bits.to_string())
                );
                let evidence = game.api_evidence.join(", ");
                println!(
                    "  evidence      {}",
                    if evidence.is_empty() {
                        "(none)"
                    } else {
                        &evidence
                    }
                );
                println!(
                    "  proton prefix {}",
                    game.proton_prefix
                        .as_deref()
                        .map_or_else(|| "(none)".into(), |path| path.display().to_string())
                );
                println!(
                    "  proton tool   {}",
                    game.proton_tool.as_deref().unwrap_or("(unknown)")
                );
                let names = |paths: &[PathBuf], basename| {
                    if paths.is_empty() {
                        return "none".to_owned();
                    }
                    paths
                        .iter()
                        .map(|path| {
                            if basename {
                                path.file_name()
                                    .unwrap_or(path.as_os_str())
                                    .to_string_lossy()
                                    .into_owned()
                            } else {
                                path.display().to_string()
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                println!("  native DLSS   {}", names(&game.native_dlss, true));
                println!("  DLSS NR model {}", names(&game.nvngx_dlssnr, false));
                println!("  routes (discovery only; run plan before installing):");
                for (label, viable) in [
                    ("A1 bridge", library::a1_advisory_viable(&game)),
                    ("A2 optiscaler", library::a2_advisory_viable(&game)),
                ] {
                    println!(
                        "    {label:<16} {}",
                        if viable { "viable" } else { "not viable" }
                    );
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let json_output = cli.json
        || matches!(
            &cli.command,
            Command::Model {
                model_json: true,
                ..
            }
        );
    match execute(cli) {
        Ok(code) => code,
        Err(err) => {
            if json_output {
                println!("{}", json!({ "ok": false, "error": err.to_string() }));
            } else {
                eprintln!("nvfku: {err}");
            }
            ExitCode::from(2)
        }
    }
}
