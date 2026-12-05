// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

use std::{
    env,
    ffi::OsStr,
    fmt,
    path::{Path, PathBuf},
};

use clap::ValueEnum;

use crate::error::XtaskError;

pub const DEFAULT_DOCKERFILE: &str = "operations/containers/runner.Dockerfile";
pub const DEFAULT_TOOL_RUNTIME_DOCKERFILE: &str =
    "operations/containers/tool-runtime/node.Dockerfile";
pub const DEFAULT_IMAGE: &str = "karakara-os:local-test";
pub const DEFAULT_TOOL_RUNTIME_IMAGE: &str = "karakara/tool-runtime:node-22";
pub const DEFAULT_CONTAINER_NAME: &str = "karakara-runner";
pub const DEFAULT_VOLUME_NAME: &str = "karakara-runner-data";
pub const DEFAULT_PORT: u16 = 18080;

pub const VERIFY_ENDPOINTS: &[&str] = &["/healthz", "/readyz", "/agents", "/openapi.json", "/"];

/// CLI runtime selection option (`auto`, `podman`, or `docker`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RuntimePreference {
    Auto,
    Podman,
    Docker,
}

/// Resolved container engine binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeKind {
    Podman,
    Docker,
}

impl RuntimeKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Podman => "podman",
            Self::Docker => "docker",
        }
    }
}

impl fmt::Display for RuntimeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Immutable configuration for building and running the standalone runner container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerConfig {
    pub runtime: RuntimeKind,
    pub repo_root: PathBuf,
    pub dockerfile: PathBuf,
    pub image: String,
    pub container_name: String,
    pub volume_name: String,
    pub port: u16,
    pub jobs: Option<u32>,
    pub env_file: Option<PathBuf>,
}

impl ContainerConfig {
    pub fn new(runtime: RuntimeKind, repo_root: PathBuf) -> Self {
        Self {
            runtime,
            repo_root,
            dockerfile: PathBuf::from(DEFAULT_DOCKERFILE),
            image: DEFAULT_IMAGE.to_owned(),
            container_name: DEFAULT_CONTAINER_NAME.to_owned(),
            volume_name: DEFAULT_VOLUME_NAME.to_owned(),
            port: DEFAULT_PORT,
            jobs: None,
            env_file: None,
        }
    }
}

/// Locate an executable binary on `path_var` (mirrors `shutil.which` / `command -v`).
pub fn find_on_path(binary: &str, path_var: Option<&OsStr>) -> Option<PathBuf> {
    let path_var = path_var?;
    for dir in env::split_paths(path_var) {
        let candidate = dir.join(binary);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    match path.metadata() {
        Ok(meta) => meta.is_file() && (meta.permissions().mode() & 0o111 != 0),
        Err(_) => false,
    }
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// Resolve container runtime from the process `PATH`.
pub fn detect_runtime(preferred: RuntimePreference) -> Result<RuntimeKind, XtaskError> {
    let path_var = env::var_os("PATH");
    detect_runtime_in_path(preferred, path_var.as_deref())
}

/// Resolve container runtime against an explicit `PATH` value (deterministic for tests).
pub fn detect_runtime_in_path(
    preferred: RuntimePreference,
    path_var: Option<&OsStr>,
) -> Result<RuntimeKind, XtaskError> {
    match preferred {
        RuntimePreference::Podman => {
            if find_on_path("podman", path_var).is_some() {
                Ok(RuntimeKind::Podman)
            } else {
                Err(XtaskError::RequestedRuntimeNotFound {
                    requested: "podman".to_owned(),
                })
            }
        }
        RuntimePreference::Docker => {
            if find_on_path("docker", path_var).is_some() {
                Ok(RuntimeKind::Docker)
            } else {
                Err(XtaskError::RequestedRuntimeNotFound {
                    requested: "docker".to_owned(),
                })
            }
        }
        RuntimePreference::Auto => {
            if find_on_path("podman", path_var).is_some() {
                Ok(RuntimeKind::Podman)
            } else if find_on_path("docker", path_var).is_some() {
                Ok(RuntimeKind::Docker)
            } else {
                Err(XtaskError::NoContainerRuntimeFound)
            }
        }
    }
}

/// Build the container image build command for `runner.Dockerfile`.
pub fn build_image_cmd(cfg: &ContainerConfig) -> Result<Vec<String>, XtaskError> {
    let mut cmd = vec![
        cfg.runtime.as_str().to_owned(),
        "build".to_owned(),
        "-f".to_owned(),
        cfg.dockerfile.to_string_lossy().into_owned(),
        "-t".to_owned(),
        cfg.image.clone(),
    ];
    if let Some(jobs) = cfg.jobs {
        if jobs == 0 {
            return Err(XtaskError::InvalidJobs { jobs });
        }
        cmd.push("--build-arg".to_owned());
        cmd.push(format!("CARGO_BUILD_JOBS={jobs}"));
    }
    cmd.push(".".to_owned());
    Ok(cmd)
}

/// Build the OCI guest image command for external tools v2 (`podman` or `docker`).
pub fn build_tool_runtime_image_cmd(
    runtime: RuntimeKind,
    dockerfile: &Path,
    image: &str,
) -> Vec<String> {
    let mut cmd = vec![runtime.as_str().to_owned(), "build".to_owned()];
    match runtime {
        RuntimeKind::Podman => {
            cmd.push("--format".to_owned());
            cmd.push("oci".to_owned());
        }
        RuntimeKind::Docker => {
            cmd.push("--provenance=false".to_owned());
        }
    }
    cmd.push("-f".to_owned());
    cmd.push(dockerfile.to_string_lossy().into_owned());
    cmd.push("-t".to_owned());
    cmd.push(image.to_owned());
    cmd.push(".".to_owned());
    cmd
}

/// Build a `<podman|docker> compose ...` command.
pub fn compose_cmd(runtime: RuntimeKind, args: &[&str]) -> Vec<String> {
    let mut cmd = vec![runtime.as_str().to_owned(), "compose".to_owned()];
    cmd.extend(args.iter().map(|arg| (*arg).to_owned()));
    cmd
}

/// Build the detached container run command.
pub fn run_container_cmd(cfg: &ContainerConfig) -> Vec<String> {
    let mut cmd = vec![
        cfg.runtime.as_str().to_owned(),
        "run".to_owned(),
        "-d".to_owned(),
        "--name".to_owned(),
        cfg.container_name.clone(),
        "-p".to_owned(),
        format!("127.0.0.1:{}:18080", cfg.port),
        "-v".to_owned(),
        format!("{}:/data", cfg.volume_name),
    ];
    if let Some(env_file) = &cfg.env_file {
        cmd.push("--env-file".to_owned());
        cmd.push(env_file.to_string_lossy().into_owned());
    }
    cmd.push(cfg.image.clone());
    cmd
}

pub fn stop_container_cmd(runtime: RuntimeKind, container_name: &str) -> Vec<String> {
    vec![
        runtime.as_str().to_owned(),
        "stop".to_owned(),
        container_name.to_owned(),
    ]
}

pub fn remove_container_cmd(runtime: RuntimeKind, container_name: &str) -> Vec<String> {
    vec![
        runtime.as_str().to_owned(),
        "rm".to_owned(),
        "-f".to_owned(),
        container_name.to_owned(),
    ]
}

pub fn remove_volume_cmd(runtime: RuntimeKind, volume_name: &str) -> Vec<String> {
    vec![
        runtime.as_str().to_owned(),
        "volume".to_owned(),
        "rm".to_owned(),
        "-f".to_owned(),
        volume_name.to_owned(),
    ]
}

pub fn remove_image_cmd(runtime: RuntimeKind, image: &str) -> Vec<String> {
    vec![
        runtime.as_str().to_owned(),
        "rmi".to_owned(),
        "-f".to_owned(),
        image.to_owned(),
    ]
}
