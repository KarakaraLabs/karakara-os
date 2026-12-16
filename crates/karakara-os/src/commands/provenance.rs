// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! `karak provenance` commands: Provenance Log verification and signing public key export.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use baml_rt_provenance::{
    ChainVerificationReport, HeadSigner, KeyFileSigner, LogVerificationReport, ProvLogChainId,
    RemoteConfig, RemoteCredentials, SIGNING_KEY_FILE_NAME, SignatureCheck, SigningPublicKey,
    SurrealBackend, SurrealStoreBuilder, VerificationMode,
};
use serde_json::json;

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

fn parse_trusted_keys(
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
