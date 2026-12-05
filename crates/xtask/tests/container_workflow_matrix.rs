// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use serde_json::Value;
use tempfile::TempDir;
use xtask::{
    deploy::{ContainerUpArgs, run_container_up_with_runtime},
    error::XtaskError,
    logger::DEFAULT_LOG_NAME,
    probe::{http_get_localhost, wait_for_ready_with},
    runtime::{
        ContainerConfig, DEFAULT_CONTAINER_NAME, DEFAULT_IMAGE, DEFAULT_PORT,
        DEFAULT_TOOL_RUNTIME_DOCKERFILE, DEFAULT_TOOL_RUNTIME_IMAGE, DEFAULT_VOLUME_NAME,
        RuntimeKind, RuntimePreference, build_image_cmd, build_tool_runtime_image_cmd, compose_cmd,
        detect_runtime_in_path, run_container_cmd,
    },
    teardown::{ContainerDownArgs, run_container_down_with_runtime},
};

fn make_stub_bin(dir: &Path, name: &str) {
    let path = dir.join(name);
    fs::write(&path, "#!/bin/sh\nexit 0\n").expect("write stub bin");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&path).expect("metadata").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).expect("chmod");
    }
}

#[test]
fn detect_runtime_in_path_matrix() {
    let both = TempDir::new().expect("tempdir");
    make_stub_bin(both.path(), "podman");
    make_stub_bin(both.path(), "docker");

    assert_eq!(
        detect_runtime_in_path(RuntimePreference::Auto, Some(both.path().as_os_str())).unwrap(),
        RuntimeKind::Podman
    );
    assert_eq!(
        detect_runtime_in_path(RuntimePreference::Docker, Some(both.path().as_os_str())).unwrap(),
        RuntimeKind::Docker
    );

    let docker_only = TempDir::new().expect("tempdir");
    make_stub_bin(docker_only.path(), "docker");
    assert_eq!(
        detect_runtime_in_path(
            RuntimePreference::Auto,
            Some(docker_only.path().as_os_str())
        )
        .unwrap(),
        RuntimeKind::Docker
    );
    assert!(matches!(
        detect_runtime_in_path(
            RuntimePreference::Podman,
            Some(docker_only.path().as_os_str())
        ),
        Err(XtaskError::RequestedRuntimeNotFound { .. })
    ));

    let empty = TempDir::new().expect("tempdir");
    assert!(matches!(
        detect_runtime_in_path(RuntimePreference::Auto, Some(empty.path().as_os_str())),
        Err(XtaskError::NoContainerRuntimeFound)
    ));
}

#[test]
fn command_builders_matrix() {
    let mut cfg = ContainerConfig::new(RuntimeKind::Podman, PathBuf::from("/repo"));
    cfg.image = "karakara-os:test".to_owned();
    cfg.jobs = Some(4);
    assert_eq!(
        build_image_cmd(&cfg).unwrap(),
        vec![
            "podman",
            "build",
            "-f",
            "operations/containers/runner.Dockerfile",
            "-t",
            "karakara-os:test",
            "--build-arg",
            "CARGO_BUILD_JOBS=4",
            ".",
        ]
    );

    cfg.jobs = Some(0);
    assert!(matches!(
        build_image_cmd(&cfg),
        Err(XtaskError::InvalidJobs { jobs: 0 })
    ));

    assert_eq!(
        build_tool_runtime_image_cmd(
            RuntimeKind::Podman,
            Path::new(DEFAULT_TOOL_RUNTIME_DOCKERFILE),
            DEFAULT_TOOL_RUNTIME_IMAGE,
        ),
        vec![
            "podman",
            "build",
            "--format",
            "oci",
            "-f",
            "operations/containers/tool-runtime/node.Dockerfile",
            "-t",
            "karakara/tool-runtime:node-22",
            ".",
        ]
    );
    assert_eq!(
        build_tool_runtime_image_cmd(
            RuntimeKind::Docker,
            Path::new(DEFAULT_TOOL_RUNTIME_DOCKERFILE),
            DEFAULT_TOOL_RUNTIME_IMAGE,
        ),
        vec![
            "docker",
            "build",
            "--provenance=false",
            "-f",
            "operations/containers/tool-runtime/node.Dockerfile",
            "-t",
            "karakara/tool-runtime:node-22",
            ".",
        ]
    );

    assert_eq!(
        compose_cmd(RuntimeKind::Podman, &["up", "-d"]),
        vec!["podman", "compose", "up", "-d"]
    );
    assert_eq!(
        compose_cmd(RuntimeKind::Docker, &["down"]),
        vec!["docker", "compose", "down"]
    );

    let mut run_cfg = ContainerConfig::new(RuntimeKind::Docker, PathBuf::from("/repo"));
    run_cfg.port = 19080;
    run_cfg.volume_name = "custom-vol".to_owned();
    run_cfg.env_file = Some(PathBuf::from(".env"));
    assert_eq!(
        run_container_cmd(&run_cfg),
        vec![
            "docker",
            "run",
            "-d",
            "--name",
            "karakara-runner",
            "-p",
            "127.0.0.1:19080:18080",
            "-v",
            "custom-vol:/data",
            "--env-file",
            ".env",
            "karakara-os:local-test",
        ]
    );
}

#[test]
fn loopback_http_probe_retries_503_then_verifies_all_endpoints() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral loopback port");
    let port = listener.local_addr().expect("local_addr").port();
    let readyz_hits = Arc::new(AtomicUsize::new(0));
    let readyz_hits_server = Arc::clone(&readyz_hits);

    // 2 initial polls (/healthz + /readyz -> 503), 2 second polls (/healthz + /readyz -> 200),
    // then 5 final verification endpoints = 9 total HTTP requests.
    let server = thread::spawn(move || {
        for _ in 0..9 {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut req_line = String::new();
            reader.read_line(&mut req_line).expect("read req line");
            let path = req_line.split_whitespace().nth(1).unwrap_or("/");

            let response = if path == "/readyz" {
                let hit = readyz_hits_server.fetch_add(1, Ordering::SeqCst);
                if hit == 0 {
                    "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                } else {
                    "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
                }
            } else {
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
            };
            stream
                .write_all(response.as_bytes())
                .expect("write response");
        }
    });

    let base_url = format!("http://127.0.0.1:{port}");
    let results = wait_for_ready_with(
        &base_url,
        Duration::from_secs(5),
        Duration::from_millis(10),
        |path| http_get_localhost(port, path, Duration::from_secs(2)),
        |_elapsed, _total| {},
        || false,
    )
    .expect("probe loop should succeed");

    server.join().expect("server thread");

    assert_eq!(results.len(), 5);
    assert!(results.iter().any(|item| item.path == "/"));
    assert!(results.iter().all(|item| item.ok && item.status == 200));
    assert!(readyz_hits.load(Ordering::SeqCst) >= 2);
}

#[test]
fn probe_timeout_and_closed_port_handling() {
    let err = wait_for_ready_with(
        "http://127.0.0.1:18080",
        Duration::from_secs(0),
        Duration::from_millis(0),
        |_path| (503, "starting".to_owned()),
        |_elapsed, _total| {},
        || false,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        XtaskError::ProbeTimeout {
            last_status: 503,
            ..
        }
    ));

    // Bind then immediately drop a listener to guarantee a closed loopback port.
    let closed_port = {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.local_addr().expect("addr").port()
    };
    let (status, detail) = http_get_localhost(closed_port, "/healthz", Duration::from_millis(200));
    assert_eq!(status, 0);
    assert!(!detail.is_empty());
}

#[test]
fn cli_dry_run_and_jsonl_logger() {
    let root = TempDir::new().expect("tempdir");

    let up_args = ContainerUpArgs {
        runtime: RuntimePreference::Auto,
        image: DEFAULT_IMAGE.to_owned(),
        name: DEFAULT_CONTAINER_NAME.to_owned(),
        volume: DEFAULT_VOLUME_NAME.to_owned(),
        port: DEFAULT_PORT,
        jobs: Some(4),
        env_file: None,
        skip_build: false,
        timeout: 60,
        dry_run: true,
    };
    run_container_up_with_runtime(&up_args, root.path(), RuntimeKind::Podman)
        .expect("deploy dry-run should succeed");

    let down_args = ContainerDownArgs {
        runtime: RuntimePreference::Auto,
        name: DEFAULT_CONTAINER_NAME.to_owned(),
        volume: DEFAULT_VOLUME_NAME.to_owned(),
        image: DEFAULT_IMAGE.to_owned(),
        purge_volume: true,
        purge_image: true,
        dry_run: true,
    };
    run_container_down_with_runtime(&down_args, root.path(), RuntimeKind::Podman)
        .expect("teardown dry-run should succeed");

    let log_file = root.path().join("logs").join(DEFAULT_LOG_NAME);
    let content = fs::read_to_string(&log_file).expect("read jsonl log");
    let lines: Vec<Value> = content
        .lines()
        .map(|line| serde_json::from_str(line).expect("valid jsonl"))
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["event_type"], "deploy");
    assert_eq!(lines[0]["action"], "start");
    assert_eq!(lines[0]["details"]["port"], DEFAULT_PORT);
    assert_eq!(lines[1]["event_type"], "teardown");
    assert_eq!(lines[1]["action"], "completed");

    let mut missing_env = up_args;
    missing_env.env_file = Some(root.path().join("does-not-exist.env"));
    assert!(matches!(
        run_container_up_with_runtime(&missing_env, root.path(), RuntimeKind::Podman),
        Err(XtaskError::EnvFileNotFound { .. })
    ));
}
