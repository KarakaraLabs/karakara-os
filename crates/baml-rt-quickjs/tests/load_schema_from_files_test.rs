// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
//
// SPDX-License-Identifier: Apache-2.0

use std::fs;

use baml_rt_core::BAML_BYTECODE_FILE;
use baml_rt_provenance::HOST_COMPACTION_BAML_FUNCTION;
use baml_rt_quickjs::{BamlRuntimeManager, baml_execution::compile_bytecode};

const HOST_CLIENTS_BAML: &str = include_str!("../../../baml_src/host/clients.baml");
const HOST_COMPACTION_BAML: &str = include_str!("../../../baml_src/host/context_compaction.baml");

const EMBEDDED_HOST_BAML: &[(&str, &str)] = &[
    ("baml_src/host/clients.baml", HOST_CLIENTS_BAML),
    (
        "baml_src/host/context_compaction.baml",
        HOST_COMPACTION_BAML,
    ),
];

/// BAML turns telemetry recording on from these variables; the host must not let it.
fn request_baml_telemetry() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: every test here calls this first, so no test reads the environment while it is
    // written.
    ONCE.call_once(|| unsafe {
        std::env::set_var("BOUNDARY_API_KEY", "local");
        std::env::set_var("BAML_TELEMETRY", "1");
    });
}

#[test]
fn load_schema_from_files_registers_embedded_host_compaction_function() {
    request_baml_telemetry();
    let mut manager = BamlRuntimeManager::new().expect("manager");
    manager
        .load_schema_from_files("baml_src", EMBEDDED_HOST_BAML)
        .expect("load embedded host BAML");

    assert!(
        manager
            .get_function_signature(HOST_COMPACTION_BAML_FUNCTION)
            .is_some()
    );
    assert!(!manager.is_recording_telemetry());
}

#[test]
fn load_schema_from_files_does_not_require_disk_root() {
    request_baml_telemetry();
    let files = &[
        ("/nonexistent/baml_src/host/clients.baml", HOST_CLIENTS_BAML),
        (
            "/nonexistent/baml_src/host/context_compaction.baml",
            HOST_COMPACTION_BAML,
        ),
    ];

    let mut manager = BamlRuntimeManager::new().expect("manager");
    manager
        .load_schema_from_files("/nonexistent/baml_src", files)
        .expect("load embedded host BAML from nonexistent root");

    assert!(
        manager
            .get_function_signature(HOST_COMPACTION_BAML_FUNCTION)
            .is_some()
    );
}

#[test]
fn load_schema_uses_packaged_bytecode_and_falls_back_to_source() {
    request_baml_telemetry();
    let package = tempfile::tempdir().expect("package dir");
    let baml_src = package.path().join("baml_src");
    // BAML takes the `host.` namespace from the folder.
    let host = baml_src.join("host");
    fs::create_dir_all(&host).expect("baml_src/host");
    fs::write(host.join("clients.baml"), HOST_CLIENTS_BAML).expect("clients");
    let source = host.join("context_compaction.baml");
    fs::write(&source, HOST_COMPACTION_BAML).expect("compaction");

    let bytecode_path = package.path().join(BAML_BYTECODE_FILE);
    fs::create_dir_all(bytecode_path.parent().expect("dist")).expect("dist");
    let bytecode = compile_bytecode(&baml_src).expect("compile bytecode");
    fs::write(&bytecode_path, &bytecode).expect("write bytecode");

    let load = || {
        let mut manager = BamlRuntimeManager::new().expect("manager");
        manager
            .load_schema(package.path().to_str().expect("utf8 path"))
            .map(|()| manager)
    };

    // Source that no longer compiles proves which of the two was loaded.
    fs::write(&source, "not baml").expect("break source");
    let manager = load().expect("load from bytecode");
    assert!(
        manager
            .get_function_signature(HOST_COMPACTION_BAML_FUNCTION)
            .is_some()
    );
    assert!(!manager.is_recording_telemetry());

    let kind = baml_artifact::ArtifactKind::Program;
    let program: bex_project::Program = baml_artifact::decode(kind, &bytecode).expect("decode");
    let other_format = baml_artifact::FORMAT_VERSION + 1;
    let mismatched = baml_artifact::encode_with_format_for_test(other_format, kind, &program)
        .expect("encode for another BAML version");
    fs::write(&bytecode_path, &mismatched).expect("write mismatched bytecode");
    assert!(load().is_err(), "mismatched bytecode must not be executed");
    fs::write(&source, HOST_COMPACTION_BAML).expect("restore source");
    let manager = load().expect("fall back to source");
    assert!(
        manager
            .get_function_signature(HOST_COMPACTION_BAML_FUNCTION)
            .is_some()
    );
    assert!(!manager.is_recording_telemetry());
}
