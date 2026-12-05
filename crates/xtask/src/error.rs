// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

use std::path::PathBuf;

use thiserror::Error;

/// Typed errors for workspace `xtask` automation commands.
#[derive(Debug, Error)]
pub enum XtaskError {
    #[error("requested container runtime '{requested}' was not found in PATH")]
    RequestedRuntimeNotFound { requested: String },

    #[error("neither 'podman' nor 'docker' was found in PATH")]
    NoContainerRuntimeFound,

    #[error("jobs must be a positive integer, got {jobs}")]
    InvalidJobs { jobs: u32 },

    #[error("env file not found: {}", path.display())]
    EnvFileNotFound { path: PathBuf },

    #[error("failed to execute '{program}': {source}")]
    CommandSpawn {
        program: String,
        #[source]
        source: std::io::Error,
    },

    #[error("command '{program}' failed (exit status {status:?}): {detail}")]
    CommandFailed {
        program: String,
        status: Option<i32>,
        detail: String,
    },

    #[error(
        "runner at {base_url} did not become ready within {timeout_secs}s \
         (last /readyz status={last_status} detail={last_detail})"
    )]
    ProbeTimeout {
        base_url: String,
        timeout_secs: u64,
        last_status: u16,
        last_detail: String,
    },

    #[error("one or more HTTP/Web UI verification checks failed at {base_url}")]
    ProbeFailed { base_url: String },

    #[error("interrupted by user (SIGINT)")]
    Interrupted,

    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
}
