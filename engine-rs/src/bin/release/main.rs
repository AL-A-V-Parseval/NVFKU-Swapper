//! Build-time tooling for Linux distribution candidates.
mod desktop;
mod metadata;
mod package;
mod verify;

use clap::{Parser, Subcommand};
use std::{io, path::PathBuf, process::ExitCode};

#[derive(Parser)]
#[command(name = "release", version)]
struct Args {
    #[command(subcommand)]
    command: Operation,
}

#[derive(Subcommand)]
enum Operation {
    /// Manage the built checkout's user-local desktop entry.
    Desktop(desktop::Options),
    /// Package the prebuilt Linux bundle and backend.
    Pack {
        #[arg(long, value_enum)]
        format: package::Format,
        #[arg(long)]
        out: PathBuf,
    },
    /// Verify trusted local candidates; executes their CLI and AppImage runtime.
    Verify {
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        source_root: Option<PathBuf>,
        #[arg(long, value_enum)]
        require_format: Vec<package::Format>,
    },
    /// Inspect the source snapshot and built Linux executables.
    Inspect {
        #[arg(long)]
        root: Option<PathBuf>,
    },
}

fn run(args: Args) -> io::Result<()> {
    match args.command {
        Operation::Desktop(options) => desktop::run(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".."),
            options,
        ),
        Operation::Pack { format, out } => package::pack(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".."),
            &out,
            format,
        ),
        Operation::Verify {
            out,
            source_root,
            require_format,
        } => verify::verify(
            &out,
            &source_root.unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")),
            &require_format,
        ),
        Operation::Inspect { root } => {
            let root = root.unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".."));
            let engine = root.join("engine-rs/target/release/nvfku");
            let bundle = root.join("app/build/linux/x64/release/bundle");
            let runtime = metadata::runtime(&engine, &bundle)?;
            let report = serde_json::json!({
                "source_provenance": metadata::source(&root)?,
                "runtime": runtime,
                "deb_dependencies": runtime.deb_dependencies()?,
                "engine_sha256": metadata::hash(&engine)?,
            });
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(())
        }
    }
}

fn main() -> ExitCode {
    match run(Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("release: {error}");
            ExitCode::FAILURE
        }
    }
}
