// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! `karak provenance` commands: Provenance Log verification, signing public key, and signed
//! Provenance Exports.

use std::{
    collections::HashSet,
    io::Write as _,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use baml_rt_provenance::{
    ChainVerificationReport, HeadSigner, KeyFileSigner, LogVerificationReport, ProvExportReport,
    ProvLogChainId, RemoteConfig, RemoteCredentials, SIGNING_KEY_FILE_NAME, SignatureCheck,
    SigningPublicKey, SurrealBackend, SurrealStoreBuilder, VerificationMode,
};
use serde_json::json;

use super::utils::{AgentPlatform, RunnerToken, join_url};

/// Options for `karak provenance verify`.
pub struct VerifyProvenanceOptions {
    pub provenance_db: Option<PathBuf>,
    pub surreal_endpoint: Option<String>,
    pub surreal_namespace: String,
    pub surreal_database: String,
    pub surreal_username: Option<String>,
    pub surreal_password: Option<String>,
    pub public_keys: Vec<String>,
    pub public_key_files: Vec<PathBuf>,
    pub hashes_only: bool,
    pub chain: Option<String>,
    pub context: Option<String>,
    pub lifecycle: bool,
    pub json: bool,
}

/// Print the Runner's current provenance signing public key without creating a key file.
pub fn public_key(state_dir: &Path, key_file: Option<&Path>, json_output: bool) -> Result<()> {
    let resolved = key_file
        .map(Path::to_path_buf)
        .unwrap_or_else(|| state_dir.join(SIGNING_KEY_FILE_NAME));
    let signer = KeyFileSigner::load_existing(&resolved).with_context(|| {
        format!(
            "could not read provenance signing key at {} (no key file was created)",
            resolved.display()
        )
    })?;
    let public_key = signer.public_key();
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "alg": signer.alg().as_str(),
                "key_id": public_key.key_id().to_hex(),
                "public_key": public_key.to_hex(),
                "key_file": resolved.display().to_string(),
            }))?
        );
    } else {
        println!("{public_key}");
    }
    Ok(())
}

/// Run on-demand Provenance Log verification directly against SurrealDB.
pub fn verify(opts: VerifyProvenanceOptions) -> Result<()> {
    let trusted_keys;
    let signatures = if opts.hashes_only {
        SignatureCheck::HashesOnly
    } else {
        trusted_keys = parse_trusted_keys(&opts.public_keys, &opts.public_key_files)?;
        SignatureCheck::Required(&trusted_keys)
    };
    let backend = resolve_backend(&opts)?;
    let target_chain = resolve_target_chain(&opts)?;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("failed to initialize async runtime for provenance verification")?;

    let report = runtime.block_on(async {
        let store = SurrealStoreBuilder::backend(backend)
            .open_existing()
            .await
            .map_err(|err| annotate_db_open_error(err, opts.provenance_db.as_deref()))?;

        let report = match target_chain {
            Some(chain_id) => {
                let chain_report = store
                    .verify_chain(&chain_id, signatures)
                    .await
                    .with_context(|| format!("failed to read chain {chain_id}"))?;
                LogVerificationReport {
                    mode: signatures.into(),
                    chains: vec![chain_report],
                }
            }
            None => store
                .verify_all_chains(signatures)
                .await
                .context("failed to read provenance log chains")?,
        };
        Ok::<_, anyhow::Error>(report)
    })?;

    if opts.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "mode": report.mode,
                "valid": report.is_valid(),
                "result": report.verdict(),
                "chains": report.chains,
            }))?
        );
    } else {
        print_human_report(&report);
    }

    if report.chains.is_empty() {
        bail!("provenance log verification failed: the database has no provenance log chains");
    }
    if !report.is_valid() {
        let failed = report.chains.iter().filter(|c| !c.is_valid()).count();
        bail!(
            "provenance log verification failed ({failed} of {} chain(s) failed)",
            report.chains.len()
        );
    }
    Ok(())
}

/// Download a signed Provenance Export from a running Runner.
pub fn export(
    base_url: &str,
    context_id: &str,
    task_id: Option<&str>,
    output: &Path,
    token: Option<RunnerToken>,
) -> Result<()> {
    let mut url = reqwest::Url::parse(&join_url(base_url, "/contexts"))
        .with_context(|| format!("invalid --url {base_url:?}"))?;
    url.path_segments_mut()
        .map_err(|()| anyhow::anyhow!("invalid --url {base_url:?}"))?
        .push(context_id)
        .push("provenance-export");
    if let Some(task_id) = task_id {
        url.query_pairs_mut().append_pair("task_id", task_id);
    }
    let export = AgentPlatform::new(token)?.get_bytes(url, "provenance export")?;

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options
        .open(output)
        .and_then(|mut file| file.write_all(&export))
        .with_context(|| format!("failed to write {}", output.display()))?;
    println!(
        "Wrote {} ({} bytes). It is signed, not encrypted: anyone who has it can read it.",
        output.display(),
        export.len()
    );
    Ok(())
}

/// Verify a Provenance Export with only the file and trusted public keys.
pub fn verify_export(
    file: &Path,
    public_keys: &[String],
    public_key_files: &[PathBuf],
    json_output: bool,
) -> Result<()> {
    let trusted_keys = read_trusted_keys(public_keys, public_key_files)?;
    if trusted_keys.is_empty() {
        bail!(
            "pass the Runner's trusted public key with --public-key or --public-key-file. Get it \
             from the Runner's operator, not from whoever sent the file"
        );
    }
    let bytes =
        std::fs::read(file).with_context(|| format!("failed to read {}", file.display()))?;
    let report = baml_rt_provenance::verify_export(&bytes, &trusted_keys)
        .context("provenance export verification failed")?;
    if json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_export_report(&report);
    }
    Ok(())
}

fn print_export_report(report: &ProvExportReport) {
    println!("VALID provenance export");
    println!("  context: {}", report.scope.context_id);
    if let Some(task_id) = &report.scope.task_id {
        println!("  task: {task_id}");
    }
    println!(
        "  runner: {} (key {}), exported at {} ms",
        report.runner_id, report.key_id, report.exported_at_ms
    );
    println!("  events: {}", report.disclosed_entries);
    for revision in &report.revisions {
        println!(
            "  revision: {} {} agent {} artifact {}",
            revision.agent_type, revision.agent_version, revision.agent_id, revision.artifact_hash
        );
    }
    for tool in &report.tool_digests {
        println!("  tool: {} {}", tool.tool_name, tool.tool_digest);
    }
    for gate in &report.gate_decisions {
        println!(
            "  gate: {} {} by {} ({})",
            gate.outcome,
            gate.tool_name.as_deref().unwrap_or("unknown tool"),
            gate.principal,
            gate.reason
        );
    }
    if report.withheld_entries > 0 {
        println!(
            "  note: {} event(s) of this context are included only as hashes; the file does not \
             show that none of them concerns this task",
            report.withheld_entries
        );
    }
    if report.entries_after_last_signed_head > 0 {
        println!(
            "  note: the last {} event(s) are covered by the export signature only",
            report.entries_after_last_signed_head
        );
    }
    for boot in &report.unresolved_boots {
        println!("  note: the revision behind boot {boot} is not in the export");
    }
    for agent in &report.agents_without_revision {
        println!("  note: no revision is recorded for agent {agent}");
    }
    for hash in &report.missing_blobs {
        println!("  note: body unavailable for {hash}");
    }
}

fn parse_trusted_keys(
    inline_keys: &[String],
    key_files: &[PathBuf],
) -> Result<Vec<SigningPublicKey>> {
    let keys = read_trusted_keys(inline_keys, key_files)?;
    if keys.is_empty() {
        bail!(
            "choose how to verify: pass the Runner's trusted public key with --public-key or \
             --public-key-file to require signatures, or pass --hashes-only for a log that was \
             never signed. --hashes-only finds corruption but not tampering: anyone with database \
             access can recompute the hashes. The database is never asked which one applies, \
             because whoever tampered with it could change the answer"
        );
    }
    Ok(keys)
}

fn read_trusted_keys(
    inline_keys: &[String],
    key_files: &[PathBuf],
) -> Result<Vec<SigningPublicKey>> {
    let mut keys = Vec::new();
    let mut seen = HashSet::new();

    for raw in inline_keys {
        let trimmed = raw.trim();
        let key = SigningPublicKey::parse_hex(trimmed).with_context(|| {
            format!("invalid --public-key {trimmed:?} (expected 64-char lowercase hex)")
        })?;
        if seen.insert(key) {
            keys.push(key);
        }
    }

    for path in key_files {
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read --public-key-file {}", path.display()))?;
        for (idx, line) in content.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let key = SigningPublicKey::parse_hex(trimmed).with_context(|| {
                format!(
                    "invalid public key at {}:{} (expected 64-char lowercase hex)",
                    path.display(),
                    idx + 1
                )
            })?;
            if seen.insert(key) {
                keys.push(key);
            }
        }
    }

    Ok(keys)
}

fn resolve_backend(opts: &VerifyProvenanceOptions) -> Result<SurrealBackend> {
    match (&opts.provenance_db, &opts.surreal_endpoint) {
        (Some(path), None) => Ok(SurrealBackend::file(path)),
        (None, Some(endpoint)) => {
            let credentials = match (&opts.surreal_username, &opts.surreal_password) {
                (Some(username), Some(password)) => Some(RemoteCredentials {
                    username: username.clone(),
                    password: password.clone(),
                }),
                (None, None) => None,
                _ => bail!(
                    "partial SurrealDB credentials: both --surreal-username and \
                     --surreal-password are required"
                ),
            };
            Ok(SurrealBackend::Remote(RemoteConfig {
                endpoint: endpoint.clone(),
                namespace: opts.surreal_namespace.clone(),
                database: opts.surreal_database.clone(),
                credentials,
            }))
        }
        (None, None) => {
            bail!("provide either --provenance-db <DIR> or --surreal-endpoint <URL>")
        }
        (Some(_), Some(_)) => {
            bail!("--provenance-db and --surreal-endpoint are mutually exclusive")
        }
    }
}

fn resolve_target_chain(opts: &VerifyProvenanceOptions) -> Result<Option<ProvLogChainId>> {
    if opts.lifecycle {
        return Ok(Some(ProvLogChainId::lifecycle()));
    }
    if let Some(context) = &opts.context {
        let trimmed = context.trim();
        if trimmed.is_empty() {
            bail!("--context cannot be empty");
        }
        let chain_id = ProvLogChainId::context(&baml_rt_core::ids::ContextId::from(trimmed));
        return Ok(Some(chain_id));
    }
    if let Some(chain) = &opts.chain {
        let trimmed = chain.trim();
        let chain_id = ProvLogChainId::try_from_raw(trimmed).with_context(|| {
            format!("invalid --chain {trimmed:?} (expected `lifecycle` or `context/<id>`)")
        })?;
        return Ok(Some(chain_id));
    }
    Ok(None)
}

fn annotate_db_open_error(
    err: baml_rt_provenance::ProvenanceError,
    provenance_db: Option<&Path>,
) -> anyhow::Error {
    let msg = err.to_string();
    if let Some(path) = provenance_db
        && msg.contains("already locked")
    {
        return anyhow::anyhow!(
            "cannot open embedded provenance database at {}: it is locked by a running Runner. \
             Stop the Runner and verify the directory, or a copy made while the Runner is stopped \
             (a copy of a running Runner's directory can be inconsistent). A log in a remote \
             SurrealDB can be verified live with --surreal-endpoint: {msg}",
            path.display()
        );
    }
    anyhow::Error::new(err).context("failed to open the provenance database")
}

fn print_human_report(report: &LogVerificationReport) {
    for chain in &report.chains {
        print_chain_report(chain, report.mode);
    }
    let failed = report.chains.iter().filter(|c| !c.is_valid()).count();
    println!(
        "Result: {} ({} chain(s), {failed} failed).",
        report.verdict(),
        report.chains.len()
    );
}

fn print_chain_report(chain: &ChainVerificationReport, mode: VerificationMode) {
    match (&chain.failure, mode) {
        (None, VerificationMode::Signatures) => println!(
            "PASS {}: {} entries, {} signed head(s)",
            chain.chain_id, chain.verified_entries, chain.verified_signed_heads
        ),
        (None, VerificationMode::HashesOnly) => println!(
            "CONSISTENT {}: {} entries, signatures not checked",
            chain.chain_id, chain.verified_entries
        ),
        (Some(failure), _) => println!("FAIL {}: {failure}", chain.chain_id),
    }

    if let Some(unsigned @ 1..) = chain.findings.entries_after_last_signed_head {
        println!(
            "  note: {unsigned} entry/entries after the last signed head are not protected by a \
             signature yet"
        );
    }
    for missing in &chain.findings.missing_blobs {
        println!("  note: {missing}");
    }
    for pending in &chain.findings.pending_projections {
        println!("  note: {pending}");
    }
    for shared in &chain.findings.shared_event_ids {
        println!("  note: {shared}");
    }
}
