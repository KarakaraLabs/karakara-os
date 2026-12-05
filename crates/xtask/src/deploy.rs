// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

use std::{
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use clap::Args;
use serde_json::json;

use crate::{
    error::XtaskError,
    logger::{DEFAULT_LOG_NAME, log_event},
    probe::{ProbeResult, http_get_localhost, wait_for_ready_with},
    runtime::{
        ContainerConfig, DEFAULT_CONTAINER_NAME, DEFAULT_IMAGE, DEFAULT_PORT, DEFAULT_VOLUME_NAME,
        RuntimeKind, RuntimePreference, build_image_cmd, detect_runtime, remove_container_cmd,
        run_container_cmd,
    },
    signals::is_interrupted,
    ui::{print_dim, print_err, print_info, print_ok, print_table},
};

/// CLI options for `cargo xtask container-up`.
#[derive(Debug, Clone, Args)]
pub struct ContainerUpArgs {
    /// Container runtime to use (auto-detects podman then docker).
    #[arg(long, value_enum, env = "CONTAINER_RUNTIME", default_value_t = RuntimePreference::Auto)]
    pub runtime: RuntimePreference,

    /// Image tag to build and run.
    #[arg(long, default_value = DEFAULT_IMAGE)]
    pub image: String,

    /// Container name.
    #[arg(long, default_value = DEFAULT_CONTAINER_NAME)]
    pub name: String,

    /// Named data volume mounted at /data.
    #[arg(long, default_value = DEFAULT_VOLUME_NAME)]
    pub volume: String,

    /// Host port mapped to container 18080.
    #[arg(long, default_value_t = DEFAULT_PORT)]
    pub port: u16,

    /// Optional CARGO_BUILD_JOBS cap for memory-constrained VMs.
    #[arg(long)]
    pub jobs: Option<u32>,

    /// Optional .env file passed to container run.
    #[arg(long)]
    pub env_file: Option<PathBuf>,

    /// Skip container image build and start the existing image.
    #[arg(long)]
    pub skip_build: bool,

    /// Seconds to wait for /healthz and /readyz to return HTTP 200.
    #[arg(long, default_value_t = 60)]
    pub timeout: u64,

    /// Print commands without executing them.
    #[arg(long)]
    pub dry_run: bool,
}

fn run_cmd(cmd: &[String], cwd: &Path, dry_run: bool) -> Result<(), XtaskError> {
    if dry_run {
        print_dim(&format!("[dry-run] {}", cmd.join(" ")));
        return Ok(());
    }
    let Some((program, args)) = cmd.split_first() else {
        return Ok(());
    };
    let status = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .status()
        .map_err(|source| XtaskError::CommandSpawn {
            program: program.clone(),
            source,
        })?;
    if !status.success() {
        return Err(XtaskError::CommandFailed {
            program: program.clone(),
            status: status.code(),
            detail: format!("command `{}` exited non-zero", cmd.join(" ")),
        });
    }
    Ok(())
}

fn render_probe_table(results: &[ProbeResult], base_url: &str) {
    let rows: Vec<Vec<String>> = results
        .iter()
        .map(|item| {
            let label = if item.path == "/" {
                "/ (Web UI)".to_owned()
            } else {
                item.path.clone()
            };
            let status_str = if item.status == 0 {
                "ERR".to_owned()
            } else {
                item.status.to_string()
            };
            let result_str = if item.ok {
                "PASS".to_owned()
            } else {
                format!("FAIL ({})", item.detail)
            };
            vec![label, status_str, result_str]
        })
        .collect();

    print_table(
        &format!("Karakara Runner + Web UI Verification ({base_url})"),
        &["Endpoint", "HTTP Status", "Result"],
        &rows,
    );
}

/// Execute `container-up` using auto-detected runtime from `PATH`.
pub fn run_container_up(args: &ContainerUpArgs, repo_root: &Path) -> Result<(), XtaskError> {
    let runtime = detect_runtime(args.runtime)?;
    run_container_up_with_runtime(args, repo_root, runtime)
}

/// Execute `container-up` with an explicitly resolved `RuntimeKind` (used by tests).
pub fn run_container_up_with_runtime(
    args: &ContainerUpArgs,
    repo_root: &Path,
    runtime: RuntimeKind,
) -> Result<(), XtaskError> {
    if let Some(env_file) = &args.env_file
        && !env_file.exists()
    {
        return Err(XtaskError::EnvFileNotFound {
            path: env_file.clone(),
        });
    }

    let mut cfg = ContainerConfig::new(runtime, repo_root.to_path_buf());
    cfg.image = args.image.clone();
    cfg.container_name = args.name.clone();
    cfg.volume_name = args.volume.clone();
    cfg.port = args.port;
    cfg.jobs = args.jobs;
    cfg.env_file = args.env_file.clone();

    let logs_dir = repo_root.join("logs");
    log_event(
        "deploy",
        "start",
        json!({
            "runtime": runtime.as_str(),
            "image": cfg.image,
            "container": cfg.container_name,
            "port": cfg.port,
            "skip_build": args.skip_build,
            "dry_run": args.dry_run,
        }),
        DEFAULT_LOG_NAME,
        &logs_dir,
    );
    print_info(&format!(
        "[deploy] Using runtime={} image={} port={}",
        runtime, cfg.image, cfg.port
    ));

    if !args.skip_build {
        print_info("[deploy] Building runner + Web UI image...");
        let build_cmd = build_image_cmd(&cfg)?;
        run_cmd(&build_cmd, repo_root, args.dry_run)?;
    }

    let rm_cmd = remove_container_cmd(runtime, &cfg.container_name);
    if args.dry_run {
        run_cmd(&rm_cmd, repo_root, true)?;
    } else if let Some((program, rm_args)) = rm_cmd.split_first() {
        // Tolerate absent container on fresh runs.
        let _ = Command::new(program)
            .args(rm_args)
            .current_dir(repo_root)
            .output();
    }

    print_info(&format!(
        "[deploy] Starting container '{}'...",
        cfg.container_name
    ));
    let launch_cmd = run_container_cmd(&cfg);
    run_cmd(&launch_cmd, repo_root, args.dry_run)?;

    if args.dry_run {
        print_ok("[deploy] Dry run complete.");
        return Ok(());
    }

    let base_url = format!("http://127.0.0.1:{}", cfg.port);
    let is_tty = io::stdout().is_terminal();
    print_info(&format!(
        "[deploy] Waiting for runner probes at {base_url}..."
    ));

    let port = cfg.port;
    let results = wait_for_ready_with(
        &base_url,
        Duration::from_secs(args.timeout),
        Duration::from_secs(1),
        |path| http_get_localhost(port, path, Duration::from_secs(2)),
        |elapsed, total| {
            if is_tty {
                print!("\r[deploy] Waiting for runner probes... ({elapsed}s/{total}s)");
                let _ = io::stdout().flush();
            }
        },
        is_interrupted,
    );

    if is_tty {
        println!();
    }

    let results = match results {
        Ok(r) => r,
        Err(XtaskError::Interrupted) => {
            log_event(
                "deploy",
                "interrupted",
                json!({ "reason": "SIGINT" }),
                DEFAULT_LOG_NAME,
                &logs_dir,
            );
            return Err(XtaskError::Interrupted);
        }
        Err(err) => {
            log_event(
                "deploy",
                "error",
                json!({ "error": err.to_string() }),
                DEFAULT_LOG_NAME,
                &logs_dir,
            );
            return Err(err);
        }
    };

    render_probe_table(&results, &base_url);
    let all_ok = results.iter().all(|item| item.ok);
    log_event(
        "deploy",
        if all_ok { "verified" } else { "probe_failed" },
        json!({ "base_url": base_url, "results": results }),
        DEFAULT_LOG_NAME,
        &logs_dir,
    );

    if !all_ok {
        print_err("[deploy] One or more HTTP/Web UI checks failed.");
        return Err(XtaskError::ProbeFailed { base_url });
    }

    print_ok(&format!("[deploy] Runner + Web UI live at {base_url}"));
    Ok(())
}
