// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! Authoritative CLI test for `karak provenance public-key` and `karak provenance verify`.

use std::{
    path::Path,
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};

use baml_rt_core::ids::{ContextId, ExternalId, TaskId};
use baml_rt_provenance::{
    HeadSigner, HeadSigningIdentity, KeyFileSigner, ProvEvent, ProvenanceWriter,
    SIGNING_KEY_FILE_NAME, SigningPublicKey, SurrealStoreBuilder, allocate_activity_anchor,
    metamodel::events::TaskStatusKind,
};
use serde_json::Value;

/// Run an async block on an isolated Tokio runtime and drop the runtime so embedded SurrealKV
/// completes `kvs.shutdown()` and releases its exclusive `LOCK` file before `karak` runs.
fn with_closed_runtime<T>(f: impl std::future::Future<Output = T>) -> T {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build runtime");
    let out = rt.block_on(f);
    rt.shutdown_timeout(Duration::from_secs(5));
    out
}

fn populate_signed_file_db(db_dir: &Path, key_path: &Path) -> SigningPublicKey {
    with_closed_runtime(async {
        let signer = KeyFileSigner::load_or_create(key_path).expect("create key");
        let pub_key = signer.public_key();
        let store = SurrealStoreBuilder::file(db_dir)
            .build_uncached()
            .await
            .expect("open file store");
        store
            .install_head_signer(HeadSigningIdentity::new(
                Arc::new(signer),
                "cli-test-runner",
            ))
            .await
            .expect("install signer");

        let ctx = ContextId::from("ctx-cli");
        let task = TaskId::from_external(ExternalId::new("task-cli-1"));
        store
            .add_event(ProvEvent::task_exists(ctx.clone(), task.clone()))
            .await
            .expect("task_exists");
        store
            .add_event(ProvEvent::task_status_changed_typed_with_id(
                allocate_activity_anchor(),
                ctx,
                task,
                None,
                None,
                Some(TaskStatusKind::Completed),
            ))
            .await
            .expect("completed");
        drop(store);
        // Yield briefly so SurrealDB's local router task observes channel close and shuts down KVS.
        tokio::time::sleep(Duration::from_millis(50)).await;
        pub_key
    })
}

/// Run `karak provenance verify` and return (success, stdout, stderr).
fn run_verify(karak: &str, db: &Path, args: &[&str]) -> (bool, String, String) {
    let out = Command::new(karak)
        .args(["provenance", "verify", "--provenance-db"])
        .arg(db)
        .args(args)
        .output()
        .expect("run karak provenance verify");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn karak_provenance_public_key_and_verify_cli() {
    let karak = env!("CARGO_BIN_EXE_karak");
    let dir = tempfile::tempdir().expect("tempdir");
    let state_dir = dir.path().join("state");
    let db_dir = dir.path().join("prov.db");
    std::fs::create_dir_all(&state_dir).expect("create state dir");
    let key_path = state_dir.join(SIGNING_KEY_FILE_NAME);

    // 1. `public-key` fails when missing and must NOT create the key file as a side effect.
    let missing_out = Command::new(karak)
        .args(["provenance", "public-key", "--state-dir"])
        .arg(&state_dir)
        .output()
        .expect("run karak provenance public-key (missing)");
    assert!(
        !missing_out.status.success(),
        "public-key must fail when key file does not exist"
    );
    assert!(
        !key_path.exists(),
        "public-key must never create a signing key file as a side effect"
    );

    // 2. Populate a file-backed provenance store with a signed chain, then close it cleanly.
    let expected_key = populate_signed_file_db(&db_dir, &key_path);

    // 3. `public-key` prints the exact 64-char lowercase hex public key.
    let key_out = Command::new(karak)
        .args(["provenance", "public-key", "--state-dir"])
        .arg(&state_dir)
        .output()
        .expect("run karak provenance public-key");
    assert!(
        key_out.status.success(),
        "public-key failed: {}",
        String::from_utf8_lossy(&key_out.stderr)
    );
    let printed_key = String::from_utf8_lossy(&key_out.stdout).trim().to_string();
    assert_eq!(printed_key, expected_key.to_hex());

    // 4. `verify` passes on the untampered DB with the trusted public key.
    let ok_out = Command::new(karak)
        .args(["provenance", "verify", "--provenance-db"])
        .arg(&db_dir)
        .args(["--public-key", &printed_key, "--json"])
        .output()
        .expect("run karak provenance verify (pass)");
    assert!(
        ok_out.status.success(),
        "verify should pass: stdout={} stderr={}",
        String::from_utf8_lossy(&ok_out.stdout),
        String::from_utf8_lossy(&ok_out.stderr)
    );
    let report: Value = serde_json::from_slice(&ok_out.stdout).expect("valid json report");
    assert_eq!(report["chains"].as_array().unwrap().len(), 1);
    assert!(report["chains"][0]["failure"].is_null());
    assert_eq!(report["chains"][0]["verified_entries"], 2);
    assert_eq!(report["chains"][0]["verified_signed_heads"], 1);

    assert_eq!(report["mode"], "signatures");
    assert_eq!(report["valid"], true);

    // 4b. The caller has to choose a mode, and `--hashes-only` never claims more than it checked.
    let verify = |db: &Path, args: &[&str]| run_verify(karak, db, args);
    let (ok, _, stderr) = verify(&db_dir, &[]);
    assert!(!ok && stderr.contains("--hashes-only") && stderr.contains("--public-key"));
    let (ok, _, _) = verify(&db_dir, &["--hashes-only", "--public-key", &printed_key]);
    assert!(!ok, "the two modes are mutually exclusive");
    let (ok, stdout, _) = verify(&db_dir, &["--hashes-only"]);
    assert!(
        ok && stdout.contains("hashes consistent, NOT tamper-proof"),
        "{stdout}"
    );
    let (ok, stdout, _) = verify(&db_dir, &["--hashes-only", "--json"]);
    let hashes_only: Value = serde_json::from_str(&stdout).expect("valid json report");
    assert!(ok);
    assert_eq!(hashes_only["mode"], "hashes_only");
    assert_eq!(hashes_only["result"], "hashes consistent, NOT tamper-proof");

    // 4c. Nothing to verify is a failure in both modes, and leaves the directory as it was.
    let empty_dir = dir.path().join("empty");
    std::fs::create_dir(&empty_dir).expect("create empty dir");
    for mode in [&["--hashes-only"][..], &["--public-key", &printed_key]] {
        let unknown_chain = [mode, &["--context", "no-such-context"]].concat();
        let (ok, stdout, _) = verify(&db_dir, &unknown_chain);
        assert!(
            !ok && stdout.contains("not found"),
            "unknown chain: {stdout}"
        );

        let (ok, _, stderr) = verify(&empty_dir, mode);
        assert!(
            !ok && stderr.contains("no provenance database at"),
            "{stderr}"
        );
        let left = std::fs::read_dir(&empty_dir)
            .expect("read empty dir")
            .count();
        assert_eq!(left, 0, "verify wrote into an empty directory");
    }

    // 4d. Help never prints secrets taken from the environment.
    for command in [
        &["provenance", "verify", "--help"][..],
        &["serve", "--help"],
    ] {
        let help = Command::new(karak)
            .args(command)
            .env("SURREAL_PASS", "s3cret-pass")
            .env("RUNNER_TOKEN", "s3cret-token")
            .output()
            .expect("run karak --help");
        let text = String::from_utf8_lossy(&help.stdout);
        assert!(help.status.success() && text.contains("SURREAL_PASS"));
        assert!(!text.contains("s3cret"), "{command:?} printed a secret");
    }

    // 5. `verify` fails with an unsupplied key and names the missing key_id.
    let other_key_path = dir.path().join("other.key");
    std::fs::write(&other_key_path, [99u8; 32]).expect("write other seed");
    let other_key = KeyFileSigner::load_existing(&other_key_path)
        .expect("load other")
        .public_key();
    let untrusted_out = Command::new(karak)
        .args(["provenance", "verify", "--provenance-db"])
        .arg(&db_dir)
        .args(["--public-key", &other_key.to_hex()])
        .output()
        .expect("run karak provenance verify (untrusted)");
    assert!(
        !untrusted_out.status.success(),
        "verify must exit non-zero when signing key was not supplied"
    );
    let untrusted_stdout = String::from_utf8_lossy(&untrusted_out.stdout);
    assert!(
        untrusted_stdout.contains(&expected_key.key_id().to_hex()),
        "failure output must name the unsupplied key_id: {untrusted_stdout}"
    );

    // 6. Tamper with an entry in the DB and verify `karak provenance verify` fails non-zero.
    with_closed_runtime(async {
        let store = SurrealStoreBuilder::file(&db_dir)
            .build_uncached()
            .await
            .expect("reopen file store");
        store
            .db()
            .query("UPDATE prov_log SET event_json = '{\"tampered\":true}' WHERE seq = 0")
            .await
            .expect("tamper")
            .check()
            .expect("tamper check");
        drop(store);
        tokio::time::sleep(Duration::from_millis(50)).await;
    });

    let tampered_out = Command::new(karak)
        .args(["provenance", "verify", "--provenance-db"])
        .arg(&db_dir)
        .args(["--public-key", &printed_key])
        .output()
        .expect("run karak provenance verify (tampered)");
    assert!(
        !tampered_out.status.success(),
        "verify must exit non-zero on tampered DB"
    );
    let tampered_stdout = String::from_utf8_lossy(&tampered_out.stdout);
    assert!(
        tampered_stdout.contains("context/ctx-cli#0") && tampered_stdout.contains("event_hash"),
        "failure output must name the tampered entry: {tampered_stdout}"
    );
}

/// Start `karak serve` on `db`, wait until its log contains `ready`, then stop it.
fn serve_until(db: &Path, state_dir: &Path, args: &[&str], ready: &str) -> String {
    let log_path = state_dir.join("serve.log");
    let log = std::fs::File::create(&log_path).expect("create serve log");
    let mut child = Command::new(env!("CARGO_BIN_EXE_karak"))
        .current_dir(state_dir)
        .args(["serve", "--serve-http", "127.0.0.1:0", "--provenance-db"])
        .arg(db)
        .arg("--state-dir")
        .arg(state_dir)
        .arg("--repository-dir")
        .arg(state_dir.join("repository"))
        .args(args)
        .env_remove("PROVENANCE_SIGNING")
        .env_remove("PROVENANCE_SIGNING_KEY_FILE")
        .env("RUST_LOG", "info,baml_rt_provenance=debug")
        .stdout(log.try_clone().expect("clone log handle"))
        .stderr(log)
        .spawn()
        .expect("spawn karak serve");
    let deadline = Instant::now() + Duration::from_secs(60);
    let text = loop {
        let text = std::fs::read_to_string(&log_path).expect("read serve log");
        if text.contains(ready) {
            break text;
        }
        let exited = child.try_wait().expect("poll karak serve");
        assert!(
            exited.is_none() && Instant::now() < deadline,
            "karak serve never logged {ready:?} (exit: {exited:?}):\n{text}"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    child.kill().expect("stop karak serve");
    child.wait().expect("wait for karak serve");
    text
}

/// Signing is opt-in per Runner: off leaves no key and no Signed Heads; turning it on later signs
/// the chains that already exist.
#[test]
fn runner_signs_the_provenance_log_only_when_asked() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (db, state_dir) = (dir.path().join("prov.db"), dir.path().join("state"));
    std::fs::create_dir(&state_dir).expect("create state dir");
    let key_path = state_dir.join(SIGNING_KEY_FILE_NAME);
    with_closed_runtime(async {
        let store = SurrealStoreBuilder::file(&db)
            .build_uncached()
            .await
            .expect("open file store");
        let task = TaskId::from_external(ExternalId::new("task-unsigned"));
        store
            .add_event(ProvEvent::task_exists(
                ContextId::from("ctx-unsigned"),
                task,
            ))
            .await
            .expect("append");
        drop(store);
        tokio::time::sleep(Duration::from_millis(50)).await;
    });
    let karak = env!("CARGO_BIN_EXE_karak");
    let signed_heads = || {
        let (ok, stdout, stderr) = run_verify(karak, &db, &["--hashes-only", "--json"]);
        assert!(ok, "{stdout}{stderr}");
        let report: Value = serde_json::from_str(&stdout).expect("json report");
        report["chains"][0]["total_signed_heads"].as_u64()
    };

    // Logged once the HTTP server is set up, which is after signing would have been.
    let ready = "HTTP API";
    let log = serve_until(
        &db,
        &state_dir,
        &["--provenance-sign-interval-secs", "1"],
        ready,
    );
    assert!(log.contains("hash-chained but not signed"), "{log}");
    assert!(
        log.contains("have no effect without --provenance-signing"),
        "{log}"
    );
    assert!(!key_path.exists(), "signing is off, yet a key was created");
    assert_eq!(signed_heads(), Some(0));

    serve_until(
        &db,
        &state_dir,
        &["--provenance-signing"],
        "head signing sweep",
    );
    assert_eq!(signed_heads(), Some(1));
    let key = KeyFileSigner::load_existing(&key_path)
        .expect("key created")
        .public_key()
        .to_hex();
    let (ok, stdout, stderr) = run_verify(karak, &db, &["--public-key", &key]);
    assert!(ok, "{stdout}{stderr}");
}
