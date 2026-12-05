// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

use std::{
    env,
    path::{Path, PathBuf},
    process::ExitCode,
};

use clap::{Parser, Subcommand};
use xtask::{
    deploy::{ContainerUpArgs, run_container_up},
    error::XtaskError,
    signals::install_sigint_handler,
    teardown::{ContainerDownArgs, run_container_down},
    ui::{print_err, print_warn},
};

#[derive(Debug, Parser)]
#[command(
    name = "xtask",
    about = "Karakara OS workspace developer automation (container lifecycle and local stacks)"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Build, start, and verify the standalone runner + Web UI OCI container.
    ContainerUp(ContainerUpArgs),
    /// Stop and remove the local runner container (and optionally volume/image).
    ContainerDown(ContainerDownArgs),
}

fn repo_root() -> Result<PathBuf, XtaskError> {
    if let Some(root) = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
    {
        return Ok(root.to_path_buf());
    }
    env::current_dir().map_err(|source| XtaskError::Io {
        context: "failed to determine current working directory".to_owned(),
        source,
    })
}

fn main() -> ExitCode {
    install_sigint_handler();
    let cli = Cli::parse();

    let root = match repo_root() {
        Ok(r) => r,
        Err(err) => {
            print_err(&format!("[xtask] {err}"));
            return ExitCode::from(1);
        }
    };

    let result = match cli.command {
        Commands::ContainerUp(args) => run_container_up(&args, &root),
        Commands::ContainerDown(args) => run_container_down(&args, &root),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(XtaskError::Interrupted) => {
            print_warn("\n[xtask] Interrupted by user (Ctrl+C). Exiting cleanly.");
            ExitCode::from(130)
        }
        Err(err) => {
            print_err(&format!("[xtask] Failed: {err}"));
            ExitCode::from(1)
        }
    }
}
