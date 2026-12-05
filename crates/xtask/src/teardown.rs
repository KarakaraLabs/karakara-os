// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

use std::{path::Path, process::Command};

use clap::Args;
use serde_json::json;

use crate::{
    error::XtaskError,
    logger::{DEFAULT_LOG_NAME, log_event},
    runtime::{
        DEFAULT_CONTAINER_NAME, DEFAULT_IMAGE, DEFAULT_VOLUME_NAME, RuntimeKind, RuntimePreference,
        detect_runtime, remove_container_cmd, remove_image_cmd, remove_volume_cmd,
        stop_container_cmd,
    },
    signals::is_interrupted,
    ui::{print_dim, print_table},
};

/// CLI options for `cargo xtask container-down`.
#[derive(Debug, Clone, Args)]
pub struct ContainerDownArgs {
    /// Container runtime to use (auto-detects podman then docker).
    #[arg(long, value_enum, env = "CONTAINER_RUNTIME", default_value_t = RuntimePreference::Auto)]
    pub runtime: RuntimePreference,

    /// Container name.
    #[arg(long, default_value = DEFAULT_CONTAINER_NAME)]
    pub name: String,

    /// Named data volume.
    #[arg(long, default_value = DEFAULT_VOLUME_NAME)]
    pub volume: String,

    /// Image tag.
    #[arg(long, default_value = DEFAULT_IMAGE)]
    pub image: String,

    /// Also delete the persisted /data volume.
    #[arg(long)]
    pub purge_volume: bool,

    /// Also delete the built runner image.
    #[arg(long)]
    pub purge_image: bool,

    /// Print commands without executing them.
    #[arg(long)]
    pub dry_run: bool,
}

fn run_cleanup_step(
    label: &str,
    cmd: &[String],
    cwd: &Path,
    dry_run: bool,
) -> Result<(String, String), XtaskError> {
    if is_interrupted() {
        return Err(XtaskError::Interrupted);
    }
    if dry_run {
        print_dim(&format!("[dry-run] {}", cmd.join(" ")));
        return Ok((label.to_owned(), "dry-run".to_owned()));
    }
    let Some((program, args)) = cmd.split_first() else {
        return Ok((label.to_owned(), "skipped".to_owned()));
    };

    let output = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .output()
        .map_err(|source| XtaskError::CommandSpawn {
            program: program.clone(),
            source,
        })?;

    if output.status.success() {
        return Ok((label.to_owned(), "removed".to_owned()));
    }

    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("no such") || lower.contains("not found") {
        Ok((label.to_owned(), "not present".to_owned()))
    } else if stderr.is_empty() {
        Ok((
            label.to_owned(),
            format!("skipped (exit {:?})", output.status.code()),
        ))
    } else {
        Ok((label.to_owned(), format!("skipped ({stderr})")))
    }
}

/// Execute `container-down` using auto-detected runtime from `PATH`.
pub fn run_container_down(args: &ContainerDownArgs, repo_root: &Path) -> Result<(), XtaskError> {
    let runtime = detect_runtime(args.runtime)?;
    run_container_down_with_runtime(args, repo_root, runtime)
}

/// Execute `container-down` with an explicitly resolved `RuntimeKind` (used by tests).
pub fn run_container_down_with_runtime(
    args: &ContainerDownArgs,
    repo_root: &Path,
    runtime: RuntimeKind,
) -> Result<(), XtaskError> {
    let mut steps: Vec<(String, Vec<String>)> = vec![
        (
            format!("stop container ({})", args.name),
            stop_container_cmd(runtime, &args.name),
        ),
        (
            format!("remove container ({})", args.name),
            remove_container_cmd(runtime, &args.name),
        ),
    ];

    if args.purge_volume {
        steps.push((
            format!("remove volume ({})", args.volume),
            remove_volume_cmd(runtime, &args.volume),
        ));
    }
    if args.purge_image {
        steps.push((
            format!("remove image ({})", args.image),
            remove_image_cmd(runtime, &args.image),
        ));
    }

    let logs_dir = repo_root.join("logs");
    let mut outcomes: Vec<(String, String)> = Vec::with_capacity(steps.len());
    for (label, cmd) in &steps {
        match run_cleanup_step(label, cmd, repo_root, args.dry_run) {
            Ok(outcome) => outcomes.push(outcome),
            Err(XtaskError::Interrupted) => {
                log_event(
                    "teardown",
                    "interrupted",
                    json!({ "reason": "SIGINT" }),
                    DEFAULT_LOG_NAME,
                    &logs_dir,
                );
                return Err(XtaskError::Interrupted);
            }
            Err(err) => return Err(err),
        }
    }

    let rows: Vec<Vec<String>> = outcomes
        .iter()
        .map(|(step, status)| vec![step.clone(), status.clone()])
        .collect();
    print_table(
        &format!("Karakara Runner Teardown ({runtime})"),
        &["Step", "Outcome"],
        &rows,
    );

    log_event(
        "teardown",
        "completed",
        json!({ "runtime": runtime.as_str(), "outcomes": outcomes }),
        DEFAULT_LOG_NAME,
        &logs_dir,
    );
    Ok(())
}
