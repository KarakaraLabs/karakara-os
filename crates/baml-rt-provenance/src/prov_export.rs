// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! Provenance Export: a signed JSON Lines file proving what a Context or Task recorded, checkable
//! with only the file and the Runner's public key.
//!
//! The format is documented in `docs/reference/provenance-export.md`. The last line signs the exact
//! bytes of every line before it, so no reader has to reproduce a JSON serializer. The
//! [`ProvExportReport`] is derived from the signed events; the file never carries a second copy of
//! a Revision, tool digest or Gate decision that could disagree with them.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use baml_rt_core::ids::ContextId;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{
    error::{ProvenanceError, Result},
    payload_storage,
    prov_log::{
        EntryHash, EventHash, GENESIS_PREV_HASH, ProvLogChainId, ProvLogEntry, compute_entry_hash,
        compute_event_hash, find_log_blob_refs,
    },
    signed_head::{
        HeadSignature, HeadSigningIdentity, HeadStatement, SignatureAlg, SignedHead, SigningKeyId,
        SigningPublicKey,
    },
};

/// Format identifier in the header line. A breaking change gets a new version.
pub const PROV_EXPORT_FORMAT: &str = "karakara-prov-export/v1";

/// Domain-separation prefix of the export signature.
pub const PROV_EXPORT_SIGNATURE_VERSION_TAG: &[u8] = b"karakara-prov-export-v1\0";

/// What an export covers: a whole Context, or one Task in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProvExportScope {
    pub context_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
}

impl ProvExportScope {
    pub(crate) fn chain_id(&self) -> ProvLogChainId {
        ProvLogChainId::context(&ContextId::from(self.context_id.as_str()))
    }
}

/// One line of the file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ExportLine {
    Header {
        format: String,
        scope: ProvExportScope,
        runner_id: String,
        exported_at_ms: u64,
    },
    Entry {
        chain_id: ProvLogChainId,
        seq: u64,
        prev_hash: EntryHash,
        event_hash: EventHash,
        entry_hash: EntryHash,
        /// The logged text, byte for byte. Absent when the event is outside the scope.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        event_json: Option<String>,
    },
    SignedHead {
        chain_id: ProvLogChainId,
        seq: u64,
        entry_hash: EntryHash,
        signed_at_ms: u64,
        runner_id: String,
        key_id: SigningKeyId,
        alg: String,
        signature: String,
    },
    Blob {
        sha256: String,
        body: String,
    },
    Signature {
        alg: String,
        key_id: SigningKeyId,
        signature: String,
    },
}

/// Part of one chain to put in an export.
pub(crate) struct ExportChain {
    pub entries: Vec<ExportEntry>,
    pub signed_heads: Vec<SignedHead>,
}

pub(crate) struct ExportEntry {
    pub entry: ProvLogEntry,
    /// Whether the event body is included, or only its hash.
    pub disclosed: bool,
}

/// Render and sign an export. `chains` must already have been verified: signing an unchecked log
/// would vouch for whatever the database holds.
pub(crate) async fn render_export(
    identity: &HeadSigningIdentity,
    scope: &ProvExportScope,
    exported_at_ms: u64,
    chains: &[ExportChain],
    blobs: &BTreeMap<String, String>,
) -> Result<String> {
    let mut out = String::new();
    push_line(
        &mut out,
        &ExportLine::Header {
            format: PROV_EXPORT_FORMAT.to_string(),
            scope: scope.clone(),
            runner_id: identity.runner_id().to_string(),
            exported_at_ms,
        },
    )?;
    for chain in chains {
        for ExportEntry { entry, disclosed } in &chain.entries {
            push_line(
                &mut out,
                &ExportLine::Entry {
                    chain_id: entry.chain_id.clone(),
                    seq: entry.seq,
                    prev_hash: entry.prev_hash,
                    event_hash: entry.event_hash,
                    entry_hash: entry.entry_hash,
                    event_json: disclosed.then(|| entry.event_json.clone()),
                },
            )?;
        }
        for SignedHead {
            statement,
            signature,
        } in &chain.signed_heads
        {
            push_line(
                &mut out,
                &ExportLine::SignedHead {
                    chain_id: statement.chain_id.clone(),
                    seq: statement.seq,
                    entry_hash: statement.entry_hash,
                    signed_at_ms: statement.signed_at_ms,
                    runner_id: statement.runner_id.clone(),
                    key_id: statement.key_id,
                    alg: statement.alg.as_str().to_string(),
                    signature: signature.to_string(),
                },
            )?;
        }
    }
    for (sha256, body) in blobs {
        push_line(
            &mut out,
            &ExportLine::Blob {
                sha256: sha256.clone(),
                body: body.clone(),
            },
        )?;
    }

    let signer = identity.signer();
    let signature = signer.sign(&export_signing_bytes(out.as_bytes())).await?;
    push_line(
        &mut out,
        &ExportLine::Signature {
            alg: signer.alg().as_str().to_string(),
            key_id: signer.public_key().key_id(),
            signature: signature.to_string(),
        },
    )?;
    Ok(out)
}

fn push_line(out: &mut String, line: &ExportLine) -> Result<()> {
    out.push_str(&encode_line(line)?);
    Ok(())
}

fn encode_line(line: &ExportLine) -> Result<String> {
    let mut text = serde_json::to_string(line).map_err(ProvenanceError::ExportEncode)?;
    text.push('\n');
    Ok(text)
}

/// Bytes the last line signs. Hashed first, so that a KMS with a message size limit can sign them.
fn export_signing_bytes(signed_lines: &[u8]) -> Vec<u8> {
    let mut out = PROV_EXPORT_SIGNATURE_VERSION_TAG.to_vec();
    out.extend_from_slice(&Sha256::digest(signed_lines));
    out
}

/// Why an export was rejected.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProvExportFailure {
    #[error("not a valid provenance export, line {line}: {reason}")]
    Malformed { line: usize, reason: String },
    #[error("unsupported provenance export format {format:?} (expected {PROV_EXPORT_FORMAT:?})")]
    UnsupportedFormat { format: String },
    #[error("signed with key {key_id}, which is not one of the trusted public keys")]
    UntrustedKey { key_id: SigningKeyId },
    #[error("the export signature does not match its content: the file was changed")]
    InvalidSignature,
    #[error("chain {chain_id}: {reason}")]
    Chain { chain_id: String, reason: String },
    #[error("blob {sha256}: {reason}")]
    Blob { sha256: String, reason: String },
}

/// A Revision that a Task in scope started under, or that owned its Agent in the Context.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct ExportedRevision {
    pub agent_id: String,
    pub artifact_hash: String,
    pub agent_type: String,
    pub agent_version: String,
    pub boot_event_id: String,
}

/// A Toolset digest recorded on a tool call. Only External Tools have one.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct ExportedToolDigest {
    pub tool_name: String,
    pub tool_digest: String,
}

/// A Karakara Gate decision and the principal who made it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExportedGateDecision {
    pub gate_id: String,
    pub task_id: String,
    pub agent_id: String,
    /// From the matching `gate_requested` event.
    pub tool_name: Option<String>,
    pub outcome: String,
    pub principal: Value,
    pub reason: String,
}

/// What a valid export shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProvExportReport {
    pub scope: ProvExportScope,
    pub runner_id: String,
    pub exported_at_ms: u64,
    pub key_id: SigningKeyId,
    /// Context chain entries whose event is included.
    pub disclosed_entries: usize,
    /// Context chain entries present only as a hash. The file cannot show what they contain, nor
    /// that none of them belongs to the Task.
    pub withheld_entries: usize,
    /// Context chain entries covered by the export signature but by no Signed Head.
    pub entries_after_last_signed_head: u64,
    pub revisions: Vec<ExportedRevision>,
    /// Boots the events name but the export does not contain, so their Revision is unknown.
    pub unresolved_boots: Vec<String>,
    /// Agents that took part but have no entry in `revisions`.
    pub agents_without_revision: Vec<String>,
    pub tool_digests: Vec<ExportedToolDigest>,
    pub gate_decisions: Vec<ExportedGateDecision>,
    /// Content hashes whose body the Runner no longer had.
    pub missing_blobs: Vec<String>,
}

struct ParsedEntry {
    seq: u64,
    prev_hash: EntryHash,
    event_hash: EventHash,
    entry_hash: EntryHash,
    event_json: Option<String>,
}

#[derive(Default)]
struct ParsedChain {
    entries: Vec<ParsedEntry>,
    heads: Vec<SignedHead>,
}

/// Verify an export offline. Trust comes only from `trusted_keys`.
pub fn verify_export(
    bytes: &[u8],
    trusted_keys: &[SigningPublicKey],
) -> std::result::Result<ProvExportReport, ProvExportFailure> {
    let trusted: HashMap<SigningKeyId, &SigningPublicKey> =
        trusted_keys.iter().map(|key| (key.key_id(), key)).collect();

    // 1. The signature, over the exact bytes. Nothing else is looked at before it holds.
    let (signed_lines, key_id) = verify_export_signature(bytes, &trusted)?;

    // 2. Decode the lines.
    let mut lines = signed_lines.lines().enumerate();
    let header = lines
        .next()
        .ok_or_else(|| malformed(1, "the header line is missing"))?;
    let ExportLine::Header {
        format,
        scope,
        runner_id,
        exported_at_ms,
    } = decode_header(header.1)?
    else {
        return Err(malformed(1, "the first line is not a header"));
    };
    if format != PROV_EXPORT_FORMAT {
        return Err(ProvExportFailure::UnsupportedFormat { format });
    }
    let context_chain = scope.chain_id();

    let mut chains: BTreeMap<ProvLogChainId, ParsedChain> = BTreeMap::new();
    let mut blobs: HashMap<String, String> = HashMap::new();
    for (index, text) in lines {
        let line = index + 1;
        match decode_line(line, text)? {
            ExportLine::Entry {
                chain_id,
                seq,
                prev_hash,
                event_hash,
                entry_hash,
                event_json,
            } => chains
                .entry(chain_id)
                .or_default()
                .entries
                .push(ParsedEntry {
                    seq,
                    prev_hash,
                    event_hash,
                    entry_hash,
                    event_json,
                }),
            ExportLine::SignedHead {
                chain_id,
                seq,
                entry_hash,
                signed_at_ms,
                runner_id,
                key_id,
                alg,
                signature,
            } => {
                let invalid = |e: ProvenanceError| malformed(line, e.to_string());
                let head = SignedHead {
                    statement: HeadStatement {
                        chain_id: chain_id.clone(),
                        seq,
                        entry_hash,
                        signed_at_ms,
                        runner_id,
                        key_id,
                        alg: alg.parse().map_err(invalid)?,
                    },
                    signature: HeadSignature::parse_hex(&signature).map_err(invalid)?,
                };
                chains.entry(chain_id).or_default().heads.push(head);
            }
            ExportLine::Blob { sha256, body } => {
                if payload_storage::sha256_hex_utf8(&body) != sha256 {
                    return Err(ProvExportFailure::Blob {
                        sha256,
                        reason: "the body does not match its hash".to_string(),
                    });
                }
                blobs.insert(sha256, body);
            }
            ExportLine::Header { .. } | ExportLine::Signature { .. } => {
                return Err(malformed(line, "unexpected header or signature line"));
            }
        }
    }

    // 3. The chains.
    if let Some(other) = chains
        .keys()
        .find(|id| **id != context_chain && !id.is_lifecycle())
    {
        return Err(chain_failure(other, "not part of the exported scope"));
    }
    let context = chains
        .get(&context_chain)
        .ok_or_else(|| chain_failure(&context_chain, "the export has no entries for it"))?;
    let first = context.entries.first();
    if first.is_none_or(|entry| entry.seq != 0 || entry.prev_hash != GENESIS_PREV_HASH) {
        return Err(chain_failure(
            &context_chain,
            "does not start at its first entry",
        ));
    }
    let mut entries_after_last_signed_head = 0;
    for (chain_id, chain) in &chains {
        let unsigned_tail = verify_export_chain(chain_id, chain, &trusted)?;
        if *chain_id == context_chain {
            entries_after_last_signed_head = unsigned_tail;
        } else if unsigned_tail > 0 {
            return Err(chain_failure(
                chain_id,
                "has entries after its last Signed Head",
            ));
        }
    }
    let disclosed_entries = context
        .entries
        .iter()
        .filter(|entry| entry.event_json.is_some())
        .count();
    let withheld_entries = context.entries.len() - disclosed_entries;
    if disclosed_entries == 0 {
        return Err(chain_failure(&context_chain, "the export shows no event"));
    }
    if scope.task_id.is_none() && withheld_entries > 0 {
        return Err(chain_failure(
            &context_chain,
            "a Context export must include every event",
        ));
    }

    // 4. The events.
    let mut facts = ExportFacts::default();
    let mut missing_blobs = BTreeSet::new();
    for (chain_id, chain) in &chains {
        for entry in &chain.entries {
            let Some(event_json) = &entry.event_json else {
                continue;
            };
            let at_entry =
                |reason: String| chain_failure(chain_id, format!("entry {}: {reason}", entry.seq));
            for blob_ref in find_log_blob_refs(event_json).map_err(|e| at_entry(e.to_string()))? {
                match blobs.get(&blob_ref.sha256) {
                    Some(body) if body.len() as u64 != blob_ref.bytes => {
                        return Err(ProvExportFailure::Blob {
                            sha256: blob_ref.sha256,
                            reason: format!(
                                "expected {} bytes, got {}",
                                blob_ref.bytes,
                                body.len()
                            ),
                        });
                    }
                    Some(_) => {}
                    None => {
                        missing_blobs.insert(blob_ref.sha256);
                    }
                }
            }
            let event = LoggedEventView::parse(event_json, &blobs)
                .ok_or_else(|| at_entry("the event has an unexpected shape".to_string()))?;
            facts
                .add(&event)
                .map_err(|field| at_entry(format!("the event has no `{field}`")))?;
        }
    }

    let unresolved_boots = facts
        .executed_boots
        .iter()
        .filter(|boot| !facts.boots.contains_key(*boot))
        .cloned()
        .collect();
    let resolved: BTreeSet<&String> = facts.boots.values().map(|r| &r.agent_id).collect();
    let agents_without_revision = facts
        .agents
        .iter()
        .filter(|agent| !resolved.contains(agent))
        .cloned()
        .collect();
    Ok(ProvExportReport {
        scope,
        runner_id,
        exported_at_ms,
        key_id,
        disclosed_entries,
        withheld_entries,
        entries_after_last_signed_head,
        revisions: facts.boots.into_values().collect(),
        unresolved_boots,
        agents_without_revision,
        tool_digests: facts.tool_digests.into_iter().collect(),
        gate_decisions: facts
            .gate_decisions
            .into_iter()
            .map(|mut decision| {
                decision.tool_name = facts.gate_tools.get(&decision.gate_id).cloned();
                decision
            })
            .collect(),
        missing_blobs: missing_blobs.into_iter().collect(),
    })
}

fn malformed(line: usize, reason: impl Into<String>) -> ProvExportFailure {
    ProvExportFailure::Malformed {
        line,
        reason: reason.into(),
    }
}

fn chain_failure(chain_id: &ProvLogChainId, reason: impl Into<String>) -> ProvExportFailure {
    ProvExportFailure::Chain {
        chain_id: chain_id.to_string(),
        reason: reason.into(),
    }
}

fn decode_line(line: usize, text: &str) -> std::result::Result<ExportLine, ProvExportFailure> {
    serde_json::from_str(text).map_err(|e| malformed(line, e.to_string()))
}

/// Names the format of a newer file before its unknown fields make it look malformed.
fn decode_header(text: &str) -> std::result::Result<ExportLine, ProvExportFailure> {
    #[derive(Deserialize)]
    struct Probe {
        format: String,
    }
    if let Ok(Probe { format }) = serde_json::from_str(text)
        && format != PROV_EXPORT_FORMAT
    {
        return Err(ProvExportFailure::UnsupportedFormat { format });
    }
    decode_line(1, text)
}

/// Check the last line against everything before it, and return the signed text.
fn verify_export_signature<'a>(
    bytes: &'a [u8],
    trusted: &HashMap<SigningKeyId, &SigningPublicKey>,
) -> std::result::Result<(&'a str, SigningKeyId), ProvExportFailure> {
    let text = std::str::from_utf8(bytes).map_err(|e| malformed(1, e.to_string()))?;
    let line_count = text.lines().count().max(1);
    let unterminated = text
        .strip_suffix('\n')
        .ok_or_else(|| malformed(line_count, "the file does not end with a complete line"))?;
    let split = unterminated.rfind('\n').map_or(0, |index| index + 1);
    let (signed_lines, signature_line) = text.split_at(split);

    let decoded = decode_line(line_count, signature_line)?;
    // The signature cannot cover its own line, so only one spelling of that line is accepted.
    if encode_line(&decoded).ok().as_deref() != Some(signature_line) {
        return Err(malformed(line_count, "the signature line is not canonical"));
    }
    let ExportLine::Signature {
        alg,
        key_id,
        signature,
    } = decoded
    else {
        return Err(malformed(line_count, "the last line is not a signature"));
    };
    let SignatureAlg::Ed25519 = alg
        .parse()
        .map_err(|e: ProvenanceError| malformed(line_count, e.to_string()))?;
    let signature =
        HeadSignature::parse_hex(&signature).map_err(|e| malformed(line_count, e.to_string()))?;
    let trusted_key = trusted
        .get(&key_id)
        .ok_or(ProvExportFailure::UntrustedKey { key_id })?;
    VerifyingKey::from_bytes(trusted_key.as_bytes())
        .and_then(|key| {
            key.verify_strict(
                &export_signing_bytes(signed_lines.as_bytes()),
                &Signature::from_bytes(signature.as_bytes()),
            )
        })
        .map_err(|_| ProvExportFailure::InvalidSignature)?;
    Ok((signed_lines, key_id))
}

/// Check hashes, links and Signed Heads. Returns how many entries follow the last Signed Head.
fn verify_export_chain(
    chain_id: &ProvLogChainId,
    chain: &ParsedChain,
    trusted: &HashMap<SigningKeyId, &SigningPublicKey>,
) -> std::result::Result<u64, ProvExportFailure> {
    let mut previous: Option<&ParsedEntry> = None;
    let mut hashes = HashMap::with_capacity(chain.entries.len());
    for entry in &chain.entries {
        let fail = |reason: &str| {
            Err(chain_failure(
                chain_id,
                format!("entry {}: {reason}", entry.seq),
            ))
        };
        if let Some(previous) = previous {
            if previous.seq.checked_add(1) != Some(entry.seq) {
                return fail("an entry before it is missing or out of order");
            }
            if previous.entry_hash != entry.prev_hash {
                return fail("does not link to the entry before it");
            }
        }
        if let Some(event_json) = &entry.event_json
            && compute_event_hash(event_json) != entry.event_hash
        {
            return fail("the event does not match its hash");
        }
        let expected = compute_entry_hash(chain_id, entry.seq, entry.prev_hash, entry.event_hash)
            .map_err(|e| chain_failure(chain_id, e.to_string()))?;
        if expected != entry.entry_hash {
            return fail("the entry does not match its hash");
        }
        hashes.insert(entry.seq, entry.entry_hash);
        previous = Some(entry);
    }

    let mut last_signed = None;
    for head in &chain.heads {
        let statement = &head.statement;
        let key = trusted
            .get(&statement.key_id)
            .ok_or(ProvExportFailure::UntrustedKey {
                key_id: statement.key_id,
            })?;
        head.verify_signature(key)
            .map_err(|e| chain_failure(chain_id, e.to_string()))?;
        if hashes.get(&statement.seq) != Some(&statement.entry_hash) {
            return Err(chain_failure(
                chain_id,
                format!(
                    "the Signed Head at {} does not match the entry",
                    statement.seq
                ),
            ));
        }
        last_signed = last_signed.max(Some(statement.seq));
    }
    match (previous, last_signed) {
        (Some(last), Some(signed)) => Ok(last.seq.saturating_sub(signed)),
        _ => Err(chain_failure(chain_id, "has no Signed Head")),
    }
}

/// The parts of a logged event that scoping and the report need.
///
/// Read from the JSON rather than as a `ProvEvent`, so an old event, or one whose offloaded body is
/// gone, still yields its Task, Revision and Gate facts.
pub(crate) struct LoggedEventView {
    event_id: String,
    scope_task_id: Option<String>,
    variant: String,
    fields: Value,
}

impl LoggedEventView {
    /// `{"<scope>": {"id", "task_id"?, "data": {"<variant>": {fields}}}}`, with offloaded fields
    /// filled in from `blobs` where present.
    pub(crate) fn parse(event_json: &str, blobs: &HashMap<String, String>) -> Option<Self> {
        let root: Value = serde_json::from_str(event_json).ok()?;
        let event = root.as_object()?.values().next()?;
        let (variant, fields) = event.get("data")?.as_object()?.iter().next()?;
        let mut fields = fields.clone();
        for field in fields.as_object_mut()?.values_mut() {
            let body = field
                .get("$sha256")
                .and_then(Value::as_str)
                .and_then(|hash| blobs.get(hash));
            if let Some(value) = body.and_then(|body| serde_json::from_str(body).ok()) {
                *field = value;
            }
        }
        Some(Self {
            event_id: event.get("id")?.as_str()?.to_string(),
            scope_task_id: text(event, "task_id"),
            variant: variant.clone(),
            fields,
        })
    }

    /// Whether the event names `task_id`: recorded in that Task, or an event that refers to it,
    /// such as a Gate decision or a delegation.
    pub(crate) fn belongs_to_task(&self, task_id: &str) -> bool {
        const TASK_FIELDS: [&str; 6] = [
            "task_id",
            "parent_task_id",
            "child_task_id",
            "emitter_task_id",
            "scheduling_task_id",
            "dispatch_task_id",
        ];
        let names = |value: &Value| {
            TASK_FIELDS
                .iter()
                .any(|field| value.get(field).and_then(Value::as_str) == Some(task_id))
        };
        self.scope_task_id.as_deref() == Some(task_id)
            || names(&self.fields)
            || self.fields.get("decision").is_some_and(names)
    }

    /// The Agent that a Task execution or a message belongs to.
    pub(crate) fn participant(&self) -> Option<String> {
        matches!(
            self.variant.as_str(),
            "TaskExecutionStarted" | "MessageReceived" | "MessageSent"
        )
        .then(|| text(&self.fields, "agent_id"))
        .flatten()
    }

    /// The Agent whose ownership of the Context this event records, and the boot that took it.
    ///
    /// A Task is bound once, so after a restart or redeploy only these events name the boot that
    /// carried on with it.
    pub(crate) fn ownership(&self) -> Option<(String, String)> {
        let decision = self.fields.get("decision")?;
        let boot_field = match decision.get("decision")?.as_str()? {
            "ownership_acquired" => "boot_event_id",
            "ownership_handed_off" | "ownership_taken_over" => "to_boot_event_id",
            _ => return None,
        };
        Some((text(decision, "agent_id")?, text(decision, boot_field)?))
    }

    /// The boot this event says an Agent ran under.
    pub(crate) fn executed_boot(&self) -> Option<String> {
        if self.variant == "TaskExecutionStarted" {
            return text(&self.fields, "boot_event_id");
        }
        self.ownership().map(|(_, boot)| boot)
    }
}

fn text(value: &Value, field: &str) -> Option<String> {
    value.get(field)?.as_str().map(str::to_string)
}

/// `value[field]`, or the name of the missing field.
fn required(value: &Value, field: &'static str) -> std::result::Result<String, &'static str> {
    text(value, field).ok_or(field)
}

#[derive(Default)]
struct ExportFacts {
    boots: BTreeMap<String, ExportedRevision>,
    executed_boots: BTreeSet<String>,
    agents: BTreeSet<String>,
    tool_digests: BTreeSet<ExportedToolDigest>,
    gate_tools: HashMap<String, String>,
    gate_decisions: Vec<ExportedGateDecision>,
}

impl ExportFacts {
    /// Fails with the name of a field the event should have.
    fn add(&mut self, event: &LoggedEventView) -> std::result::Result<(), &'static str> {
        let fields = &event.fields;
        self.executed_boots.extend(event.executed_boot());
        self.agents.extend(event.participant());
        match event.variant.as_str() {
            "AgentBooted" => {
                self.boots.insert(
                    event.event_id.clone(),
                    ExportedRevision {
                        agent_id: required(fields, "agent_id")?,
                        artifact_hash: required(fields, "artifact_hash")?,
                        agent_type: required(fields, "agent_type")?,
                        agent_version: required(fields, "agent_version")?,
                        boot_event_id: event.event_id.clone(),
                    },
                );
            }
            "ToolCallStarted" | "ToolCallCompleted" => {
                if let Some(tool_digest) = text(fields, "tool_digest") {
                    self.tool_digests.insert(ExportedToolDigest {
                        tool_name: required(fields, "tool_name")?,
                        tool_digest,
                    });
                }
            }
            "AuditDecision" => {
                self.add_decision(fields.get("decision").ok_or("decision")?)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn add_decision(&mut self, decision: &Value) -> std::result::Result<(), &'static str> {
        match required(decision, "decision")?.as_str() {
            "gate_requested" => {
                self.gate_tools.insert(
                    required(decision, "gate_id")?,
                    required(decision, "tool_name")?,
                );
            }
            "gate_decided" => self.gate_decisions.push(ExportedGateDecision {
                gate_id: required(decision, "gate_id")?,
                task_id: required(decision, "task_id")?,
                agent_id: required(decision, "agent_id")?,
                tool_name: None,
                outcome: required(decision, "outcome")?,
                principal: decision.get("principal").cloned().ok_or("principal")?,
                reason: required(decision, "reason")?,
            }),
            _ => {}
        }
        Ok(())
    }
}
