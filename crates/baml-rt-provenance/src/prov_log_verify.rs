// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! On-demand verification for the tamper-evident Provenance Log (ADR-0002 §6). It does not change
//! provenance records.
//!
//! Verification walks each chain's hash links, compares `prov_log_head` against the last entry,
//! checks every Signed Head against caller-supplied trusted public keys (never taking trust from
//! `prov_signing_key`), and checks present offloaded blobs against their content references.
//!
//! Anyone who can write to the database can recompute every hash, so hashes alone prove nothing
//! about tampering. The caller, never the database, says whether signatures are required
//! ([`SignatureCheck`]).
//!
//! Corrupt stored rows (bad hex, missing columns, invalid JSON, unknown signature algorithm) are
//! reported as structured [`ChainVerificationFailure`] values rather than aborting with a read
//! error.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fmt,
};

use serde::Serialize;
use serde_json::Value;

use crate::{
    payload_storage,
    prov_log::{
        EntryHash, EventHash, GENESIS_PREV_HASH, ProvLogChainId, compute_entry_hash,
        compute_event_hash, find_log_blob_refs, logged_event_id,
    },
    signed_head::{SigningKeyId, SigningPublicKey},
    surreal_store::{
        decode_log_entry_row, decode_log_head_row, decode_log_pending_row, decode_signed_head_row,
    },
};

/// Whether a chain must be covered by a Signed Head. Stated by the caller: a setting read from the
/// database could be changed by whoever tampered with the log.
#[derive(Debug, Clone, Copy)]
pub enum SignatureCheck<'a> {
    /// Every chain needs a Signed Head under one of these keys.
    Required(&'a [SigningPublicKey]),
    /// Check hashes, links, head row and blobs only. Passing is not evidence against tampering.
    HashesOnly,
}

/// Which checks a [`LogVerificationReport`] is the result of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationMode {
    Signatures,
    HashesOnly,
}

impl From<SignatureCheck<'_>> for VerificationMode {
    fn from(check: SignatureCheck<'_>) -> Self {
        match check {
            SignatureCheck::Required(_) => Self::Signatures,
            SignatureCheck::HashesOnly => Self::HashesOnly,
        }
    }
}

/// Raw row read from `provenance_payload_blob` for one content hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawBlobRow {
    /// Blob row exists with a UTF-8 string body.
    Body(String),
    /// Blob row exists, but its `body` column is missing or not a string.
    CorruptBody { reason: String },
}

/// Raw stored rows for a single Provenance Log chain before strict decoding.
#[derive(Debug, Clone, Default)]
pub struct RawChainSnapshot {
    /// Raw rows from `prov_log`, ordered by `seq ASC`.
    pub entries: Vec<Value>,
    /// Raw rows from `prov_log_head` for this chain (expected 0 or 1).
    pub heads: Vec<Value>,
    /// Raw rows from `prov_signed_head`, ordered by `seq ASC`.
    pub signed_heads: Vec<Value>,
    /// Raw rows from `prov_log_pending`, ordered by `seq ASC`.
    pub pending: Vec<Value>,
    /// Present rows from `provenance_payload_blob` keyed by `content_hash`.
    pub blobs: HashMap<String, RawBlobRow>,
}

/// An offloaded blob referenced by a log entry whose body is not present in storage.
///
/// Reported as `"body unavailable"` without failing chain verification (ADR-0002 §6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MissingBlobFinding {
    pub seq: u64,
    pub content_hash: String,
    pub expected_bytes: u64,
}

impl fmt::Display for MissingBlobFinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "entry #{}: blob {} ({} bytes): body unavailable",
            self.seq, self.content_hash, self.expected_bytes
        )
    }
}

/// A logged entry whose graph projection still has a `prov_log_pending` marker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PendingProjectionFinding {
    pub seq: u64,
    pub event_id: String,
}

impl fmt::Display for PendingProjectionFinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "entry #{} (event_id {}): pending graph projection",
            self.seq, self.event_id
        )
    }
}

/// An `event_id` shared by more than one distinct event within the same chain (ADR-0002 §3, §6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SharedEventIdFinding {
    pub event_id: String,
    pub seqs: Vec<u64>,
}

impl fmt::Display for SharedEventIdFinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "event_id {} shared by distinct events at seqs {:?}",
            self.event_id, self.seqs
        )
    }
}

/// Non-failing findings reported alongside a chain verification result (ADR-0002 §6).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ChainVerificationFindings {
    /// Referenced offloaded blobs missing from storage ("body unavailable").
    pub missing_blobs: Vec<MissingBlobFinding>,
    /// Entries with remaining `prov_log_pending` markers.
    pub pending_projections: Vec<PendingProjectionFinding>,
    /// Event IDs reused by distinct events in this chain.
    pub shared_event_ids: Vec<SharedEventIdFinding>,
    /// Number of entries after the last Signed Head, which no signature protects yet. `None` when
    /// Signed Heads were not checked or verification stopped before counting them.
    pub entries_after_last_signed_head: Option<u64>,
}

/// First failing check encountered while verifying a chain.
///
/// Every variant names the chain and the failing entry, head, or row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChainVerificationFailure {
    /// No table holds a row for this chain.
    UnknownChain {
        chain_id: String,
    },
    /// Other tables still refer to the chain, but none of its entries is left.
    EntriesMissing {
        chain_id: String,
        head_rows: usize,
        signed_heads: usize,
        pending_rows: usize,
    },
    CorruptEntryRow {
        chain_id: String,
        row_index: usize,
        seq: Option<u64>,
        reason: String,
    },
    SequenceGap {
        chain_id: String,
        expected_seq: u64,
        actual_seq: u64,
    },
    PrevHashMismatch {
        chain_id: String,
        seq: u64,
        expected: String,
        actual: String,
    },
    EventHashMismatch {
        chain_id: String,
        seq: u64,
        expected: String,
        actual: String,
    },
    EntryHashMismatch {
        chain_id: String,
        seq: u64,
        expected: String,
        actual: String,
    },
    /// The `event_id` lookup column differs from the id inside the hashed event.
    EventIdMismatch {
        chain_id: String,
        seq: u64,
        expected: String,
        actual: String,
    },
    CorruptBlob {
        chain_id: String,
        seq: u64,
        content_hash: String,
        reason: String,
    },
    CorruptHeadRow {
        chain_id: String,
        reason: String,
    },
    MissingHeadRow {
        chain_id: String,
        last_seq: u64,
    },
    HeadMismatch {
        chain_id: String,
        expected_seq: u64,
        expected_entry_hash: String,
        actual_seq: u64,
        actual_entry_hash: String,
    },
    CorruptSignedHeadRow {
        chain_id: String,
        row_index: usize,
        seq: Option<u64>,
        reason: String,
    },
    /// Signed Head was made with a key whose `key_id` was not in the supplied trusted keys.
    /// Distinct from [`Self::SignedHeadInvalidSignature`].
    SignedHeadUntrustedKey {
        chain_id: String,
        seq: u64,
        key_id: String,
    },
    /// Signed Head matched a supplied trusted key by `key_id`, but cryptographic verification failed.
    SignedHeadInvalidSignature {
        chain_id: String,
        seq: u64,
        key_id: String,
        reason: String,
    },
    /// Signed Head's `seq` or `entry_hash` does not match the chain entry at that position.
    SignedHeadEntryMismatch {
        chain_id: String,
        seq: u64,
        expected_entry_hash: Option<String>,
        actual_entry_hash: String,
    },
    /// The head row says the chain was signed at `seq`, but that Signed Head is gone.
    StampedHeadMissing {
        chain_id: String,
        seq: u64,
    },
    /// Signatures are required and the chain has no Signed Head.
    UnsignedChain {
        chain_id: String,
        entries: usize,
    },
    CorruptPendingRow {
        chain_id: String,
        row_index: usize,
        seq: Option<u64>,
        reason: String,
    },
}

impl fmt::Display for ChainVerificationFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownChain { chain_id } => {
                write!(f, "chain {chain_id}: not found in this provenance log")
            }
            Self::EntriesMissing {
                chain_id,
                head_rows,
                signed_heads,
                pending_rows,
            } => write!(
                f,
                "chain {chain_id}: all entries are missing, but {head_rows} head row(s), \
                 {signed_heads} signed head(s) and {pending_rows} pending row(s) remain"
            ),
            Self::EventIdMismatch {
                chain_id,
                seq,
                expected,
                actual,
            } => write!(
                f,
                "entry {chain_id}#{seq}: event_id column mismatch (hashed event has {expected}, \
                 column has {actual})"
            ),
            Self::StampedHeadMissing { chain_id, seq } => write!(
                f,
                "chain {chain_id}: the head row records a signature at seq {seq}, but that signed \
                 head is missing"
            ),
            Self::UnsignedChain { chain_id, entries } => write!(
                f,
                "chain {chain_id}: {entries} entry/entries and no signed head; either the chain \
                 was never signed or its signed heads were deleted. On a live Runner a new chain \
                 stays unsigned until the next signing sweep (30s by default): retry after it"
            ),
            Self::CorruptEntryRow {
                chain_id,
                row_index,
                seq,
                reason,
            } => match seq {
                Some(seq) => write!(
                    f,
                    "entry {chain_id}#{seq} (row {row_index}): corrupt stored row: {reason}"
                ),
                None => write!(
                    f,
                    "entry {chain_id} (row {row_index}): corrupt stored row: {reason}"
                ),
            },
            Self::SequenceGap {
                chain_id,
                expected_seq,
                actual_seq,
            } => write!(
                f,
                "entry {chain_id}#{actual_seq}: sequence gap (expected seq {expected_seq}, found {actual_seq})"
            ),
            Self::PrevHashMismatch {
                chain_id,
                seq,
                expected,
                actual,
            } => write!(
                f,
                "entry {chain_id}#{seq}: prev_hash mismatch (expected {expected}, got {actual})"
            ),
            Self::EventHashMismatch {
                chain_id,
                seq,
                expected,
                actual,
            } => write!(
                f,
                "entry {chain_id}#{seq}: event_hash mismatch (expected {expected}, got {actual})"
            ),
            Self::EntryHashMismatch {
                chain_id,
                seq,
                expected,
                actual,
            } => write!(
                f,
                "entry {chain_id}#{seq}: entry_hash mismatch (expected {expected}, got {actual})"
            ),
            Self::CorruptBlob {
                chain_id,
                seq,
                content_hash,
                reason,
            } => write!(
                f,
                "entry {chain_id}#{seq}: offloaded blob {content_hash} is corrupt: {reason}"
            ),
            Self::CorruptHeadRow { chain_id, reason } => {
                write!(f, "chain {chain_id}: corrupt prov_log_head row: {reason}")
            }
            Self::MissingHeadRow { chain_id, last_seq } => write!(
                f,
                "chain {chain_id}: missing prov_log_head row (last entry is seq {last_seq})"
            ),
            Self::HeadMismatch {
                chain_id,
                expected_seq,
                expected_entry_hash,
                actual_seq,
                actual_entry_hash,
            } => write!(
                f,
                "chain {chain_id}: prov_log_head (seq {actual_seq}, hash {actual_entry_hash}) \
                 does not match last entry (seq {expected_seq}, hash {expected_entry_hash})"
            ),
            Self::CorruptSignedHeadRow {
                chain_id,
                row_index,
                seq,
                reason,
            } => match seq {
                Some(seq) => write!(
                    f,
                    "signed head {chain_id}#{seq} (row {row_index}): corrupt stored row: {reason}"
                ),
                None => write!(
                    f,
                    "signed head {chain_id} (row {row_index}): corrupt stored row: {reason}"
                ),
            },
            Self::SignedHeadUntrustedKey {
                chain_id,
                seq,
                key_id,
            } => write!(
                f,
                "signed head {chain_id}#{seq}: signing key {key_id} was not supplied as a trusted public key"
            ),
            Self::SignedHeadInvalidSignature {
                chain_id,
                seq,
                key_id,
                reason,
            } => write!(
                f,
                "signed head {chain_id}#{seq}: invalid signature under key {key_id}: {reason}"
            ),
            Self::SignedHeadEntryMismatch {
                chain_id,
                seq,
                expected_entry_hash,
                actual_entry_hash,
            } => match expected_entry_hash {
                Some(expected) => write!(
                    f,
                    "signed head {chain_id}#{seq}: entry_hash {actual_entry_hash} does not match chain entry {expected}"
                ),
                None => write!(
                    f,
                    "signed head {chain_id}#{seq}: references entry not present in chain (entry_hash {actual_entry_hash})"
                ),
            },
            Self::CorruptPendingRow {
                chain_id,
                row_index,
                seq,
                reason,
            } => match seq {
                Some(seq) => write!(
                    f,
                    "pending projection {chain_id}#{seq} (row {row_index}): corrupt stored row: {reason}"
                ),
                None => write!(
                    f,
                    "pending projection {chain_id} (row {row_index}): corrupt stored row: {reason}"
                ),
            },
        }
    }
}

/// Verification report for one Provenance Log chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChainVerificationReport {
    pub chain_id: String,
    pub verified_entries: usize,
    pub total_entries: usize,
    pub verified_signed_heads: usize,
    pub total_signed_heads: usize,
    pub failure: Option<ChainVerificationFailure>,
    pub findings: ChainVerificationFindings,
}

impl ChainVerificationReport {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.failure.is_none()
    }
}

/// Verification report across one or more Provenance Log chains.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogVerificationReport {
    pub mode: VerificationMode,
    pub chains: Vec<ChainVerificationReport>,
}

impl LogVerificationReport {
    /// A log without chains is not valid: an empty or wrong database must not pass.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        !self.chains.is_empty() && self.chains.iter().all(ChainVerificationReport::is_valid)
    }

    /// One-line result that never claims more than [`Self::mode`] can show.
    #[must_use]
    pub fn verdict(&self) -> &'static str {
        match (self.is_valid(), self.mode) {
            (false, _) => "verification FAILED",
            (true, VerificationMode::Signatures) => "hashes and signed heads verified",
            (true, VerificationMode::HashesOnly) => "hashes consistent, NOT tamper-proof",
        }
    }
}

/// Verify one Provenance Log chain from its raw stored rows.
///
/// Stops at the first failing entry, head, Signed Head, or corrupt row and names it in
/// [`ChainVerificationReport::failure`]. Non-failing observations (missing blobs, pending
/// projections, shared event IDs, unsigned tail length) are collected in
/// [`ChainVerificationReport::findings`].
///
/// Trust comes solely from `signatures`; `prov_signing_key` is never consulted.
#[must_use]
pub fn verify_chain_raw(
    chain_id: &str,
    snapshot: &RawChainSnapshot,
    signatures: SignatureCheck<'_>,
) -> ChainVerificationReport {
    let mut report = ChainVerificationReport {
        chain_id: chain_id.to_string(),
        verified_entries: 0,
        total_entries: snapshot.entries.len(),
        verified_signed_heads: 0,
        total_signed_heads: snapshot.signed_heads.len(),
        failure: None,
        findings: ChainVerificationFindings::default(),
    };

    let expected_chain_id = match ProvLogChainId::try_from_raw(chain_id) {
        Ok(id) => id,
        Err(err) => {
            report.failure = Some(if !snapshot.entries.is_empty() {
                ChainVerificationFailure::CorruptEntryRow {
                    chain_id: chain_id.to_string(),
                    row_index: 0,
                    seq: snapshot.entries[0].get("seq").and_then(Value::as_u64),
                    reason: err.to_string(),
                }
            } else if !snapshot.heads.is_empty() {
                ChainVerificationFailure::CorruptHeadRow {
                    chain_id: chain_id.to_string(),
                    reason: err.to_string(),
                }
            } else if !snapshot.signed_heads.is_empty() {
                ChainVerificationFailure::CorruptSignedHeadRow {
                    chain_id: chain_id.to_string(),
                    row_index: 0,
                    seq: snapshot.signed_heads[0].get("seq").and_then(Value::as_u64),
                    reason: err.to_string(),
                }
            } else if !snapshot.pending.is_empty() {
                ChainVerificationFailure::CorruptPendingRow {
                    chain_id: chain_id.to_string(),
                    row_index: 0,
                    seq: snapshot.pending[0].get("seq").and_then(Value::as_u64),
                    reason: err.to_string(),
                }
            } else {
                ChainVerificationFailure::CorruptEntryRow {
                    chain_id: chain_id.to_string(),
                    row_index: 0,
                    seq: None,
                    reason: err.to_string(),
                }
            });
            return report;
        }
    };

    if snapshot.entries.is_empty() {
        let (head_rows, signed_heads, pending_rows) = (
            snapshot.heads.len(),
            snapshot.signed_heads.len(),
            snapshot.pending.len(),
        );
        let chain_id = chain_id.to_string();
        report.failure = Some(if head_rows + signed_heads + pending_rows == 0 {
            ChainVerificationFailure::UnknownChain { chain_id }
        } else {
            ChainVerificationFailure::EntriesMissing {
                chain_id,
                head_rows,
                signed_heads,
                pending_rows,
            }
        });
        return report;
    }

    // 1. Walk `prov_log` entries in seq order: decode, gap check, hash chain, blob verification.
    let mut expected_prev = GENESIS_PREV_HASH;
    let mut hashes_by_seq: HashMap<u64, EntryHash> = HashMap::with_capacity(snapshot.entries.len());
    let mut last_entry: Option<(u64, EntryHash)> = None;
    let mut event_id_occurrences: HashMap<String, Vec<(u64, EventHash)>> = HashMap::new();

    for (row_index, row) in snapshot.entries.iter().enumerate() {
        let raw_seq = row.get("seq").and_then(Value::as_u64);
        let entry = match decode_log_entry_row(row) {
            Ok(entry) => entry,
            Err(err) => {
                report.failure = Some(ChainVerificationFailure::CorruptEntryRow {
                    chain_id: chain_id.to_string(),
                    row_index,
                    seq: raw_seq,
                    reason: err.to_string(),
                });
                return report;
            }
        };
        if entry.chain_id != expected_chain_id {
            report.failure = Some(ChainVerificationFailure::CorruptEntryRow {
                chain_id: chain_id.to_string(),
                row_index,
                seq: Some(entry.seq),
                reason: format!(
                    "row chain_id {} does not match expected chain {}",
                    entry.chain_id, expected_chain_id
                ),
            });
            return report;
        }

        let expected_seq = row_index as u64;
        if entry.seq != expected_seq {
            report.failure = Some(ChainVerificationFailure::SequenceGap {
                chain_id: chain_id.to_string(),
                expected_seq,
                actual_seq: entry.seq,
            });
            return report;
        }

        if entry.prev_hash != expected_prev {
            report.failure = Some(ChainVerificationFailure::PrevHashMismatch {
                chain_id: chain_id.to_string(),
                seq: entry.seq,
                expected: expected_prev.to_hex(),
                actual: entry.prev_hash.to_hex(),
            });
            return report;
        }

        let recomputed_event_hash = compute_event_hash(&entry.event_json);
        if entry.event_hash != recomputed_event_hash {
            report.failure = Some(ChainVerificationFailure::EventHashMismatch {
                chain_id: chain_id.to_string(),
                seq: entry.seq,
                expected: recomputed_event_hash.to_hex(),
                actual: entry.event_hash.to_hex(),
            });
            return report;
        }

        let recomputed_entry_hash = match compute_entry_hash(
            &entry.chain_id,
            entry.seq,
            entry.prev_hash,
            entry.event_hash,
        ) {
            Ok(hash) => hash,
            Err(err) => {
                report.failure = Some(ChainVerificationFailure::CorruptEntryRow {
                    chain_id: chain_id.to_string(),
                    row_index,
                    seq: Some(entry.seq),
                    reason: err.to_string(),
                });
                return report;
            }
        };
        if entry.entry_hash != recomputed_entry_hash {
            report.failure = Some(ChainVerificationFailure::EntryHashMismatch {
                chain_id: chain_id.to_string(),
                seq: entry.seq,
                expected: recomputed_entry_hash.to_hex(),
                actual: entry.entry_hash.to_hex(),
            });
            return report;
        }

        match logged_event_id(&entry.event_json) {
            Some(id) if id == entry.event_id.as_str() => {}
            Some(id) => {
                report.failure = Some(ChainVerificationFailure::EventIdMismatch {
                    chain_id: chain_id.to_string(),
                    seq: entry.seq,
                    expected: id,
                    actual: entry.event_id.as_str().to_string(),
                });
                return report;
            }
            None => {
                report.failure = Some(ChainVerificationFailure::CorruptEntryRow {
                    chain_id: chain_id.to_string(),
                    row_index,
                    seq: Some(entry.seq),
                    reason: "event_json has no event id".to_string(),
                });
                return report;
            }
        }

        let blob_refs = match find_log_blob_refs(&entry.event_json) {
            Ok(refs) => refs,
            Err(err) => {
                report.failure = Some(ChainVerificationFailure::CorruptEntryRow {
                    chain_id: chain_id.to_string(),
                    row_index,
                    seq: Some(entry.seq),
                    reason: err.to_string(),
                });
                return report;
            }
        };
        for blob_ref in blob_refs {
            match snapshot.blobs.get(&blob_ref.sha256) {
                None => {
                    report.findings.missing_blobs.push(MissingBlobFinding {
                        seq: entry.seq,
                        content_hash: blob_ref.sha256,
                        expected_bytes: blob_ref.bytes,
                    });
                }
                Some(RawBlobRow::CorruptBody { reason }) => {
                    report.failure = Some(ChainVerificationFailure::CorruptBlob {
                        chain_id: chain_id.to_string(),
                        seq: entry.seq,
                        content_hash: blob_ref.sha256,
                        reason: reason.clone(),
                    });
                    return report;
                }
                Some(RawBlobRow::Body(body)) => {
                    if body.len() as u64 != blob_ref.bytes {
                        report.failure = Some(ChainVerificationFailure::CorruptBlob {
                            chain_id: chain_id.to_string(),
                            seq: entry.seq,
                            content_hash: blob_ref.sha256,
                            reason: format!(
                                "byte length mismatch: expected {}, got {}",
                                blob_ref.bytes,
                                body.len()
                            ),
                        });
                        return report;
                    }
                    let actual_hash = payload_storage::sha256_hex_utf8(body);
                    if actual_hash != blob_ref.sha256 {
                        report.failure = Some(ChainVerificationFailure::CorruptBlob {
                            chain_id: chain_id.to_string(),
                            seq: entry.seq,
                            content_hash: blob_ref.sha256,
                            reason: format!("sha256 mismatch: actual {actual_hash}"),
                        });
                        return report;
                    }
                }
            }
        }

        event_id_occurrences
            .entry(entry.event_id.as_str().to_string())
            .or_default()
            .push((entry.seq, entry.event_hash));

        expected_prev = entry.entry_hash;
        hashes_by_seq.insert(entry.seq, entry.entry_hash);
        last_entry = Some((entry.seq, entry.entry_hash));
        report.verified_entries += 1;
    }

    // 2. Check `prov_log_head` matches the last entry.
    if snapshot.heads.len() > 1 {
        report.failure = Some(ChainVerificationFailure::CorruptHeadRow {
            chain_id: chain_id.to_string(),
            reason: format!(
                "expected at most 1 prov_log_head row, found {}",
                snapshot.heads.len()
            ),
        });
        return report;
    }
    let mut stamped_seq = None;
    if let Some((last_seq, last_hash)) = last_entry {
        let Some(head_row) = snapshot.heads.first() else {
            report.failure = Some(ChainVerificationFailure::MissingHeadRow {
                chain_id: chain_id.to_string(),
                last_seq,
            });
            return report;
        };
        let head = match decode_log_head_row(head_row) {
            Ok(head) => head,
            Err(err) => {
                report.failure = Some(ChainVerificationFailure::CorruptHeadRow {
                    chain_id: chain_id.to_string(),
                    reason: err.to_string(),
                });
                return report;
            }
        };
        if head.chain_id != expected_chain_id {
            report.failure = Some(ChainVerificationFailure::CorruptHeadRow {
                chain_id: chain_id.to_string(),
                reason: format!(
                    "row chain_id {} does not match expected chain {}",
                    head.chain_id, expected_chain_id
                ),
            });
            return report;
        }
        if head.seq != last_seq || head.entry_hash != last_hash {
            report.failure = Some(ChainVerificationFailure::HeadMismatch {
                chain_id: chain_id.to_string(),
                expected_seq: last_seq,
                expected_entry_hash: last_hash.to_hex(),
                actual_seq: head.seq,
                actual_entry_hash: head.entry_hash.to_hex(),
            });
            return report;
        }
        stamped_seq = head.stamped_seq;
    }

    // 3. Verify the Signed Heads, if the caller requires them.
    if let SignatureCheck::Required(trusted_keys) = signatures {
        let signed_seq = match verify_signed_heads(
            &expected_chain_id,
            &snapshot.signed_heads,
            trusted_keys,
            &hashes_by_seq,
            stamped_seq,
            &mut report.verified_signed_heads,
        ) {
            Ok(seq) => seq,
            Err(failure) => {
                report.failure = Some(failure);
                return report;
            }
        };
        report.findings.entries_after_last_signed_head =
            last_entry.map(|(last_seq, _)| last_seq.saturating_sub(signed_seq));
    }

    // 4. Decode pending projections for non-failing reporting.
    for (row_index, row) in snapshot.pending.iter().enumerate() {
        let raw_seq = row.get("seq").and_then(Value::as_u64);
        let pending = match decode_log_pending_row(row) {
            Ok(pending) => pending,
            Err(err) => {
                report.failure = Some(ChainVerificationFailure::CorruptPendingRow {
                    chain_id: chain_id.to_string(),
                    row_index,
                    seq: raw_seq,
                    reason: err.to_string(),
                });
                return report;
            }
        };
        if pending.chain_id != expected_chain_id {
            report.failure = Some(ChainVerificationFailure::CorruptPendingRow {
                chain_id: chain_id.to_string(),
                row_index,
                seq: Some(pending.seq),
                reason: format!(
                    "row chain_id {} does not match expected chain {}",
                    pending.chain_id, expected_chain_id
                ),
            });
            return report;
        }
        report
            .findings
            .pending_projections
            .push(PendingProjectionFinding {
                seq: pending.seq,
                event_id: pending.event_id.as_str().to_string(),
            });
    }

    // 5. Report event IDs shared by distinct events.
    let mut shared: Vec<SharedEventIdFinding> = event_id_occurrences
        .into_iter()
        .filter_map(|(event_id, occurrences)| {
            let distinct_hashes: HashSet<EventHash> =
                occurrences.iter().map(|(_, hash)| *hash).collect();
            if distinct_hashes.len() > 1 {
                let seqs = occurrences.into_iter().map(|(seq, _)| seq).collect();
                Some(SharedEventIdFinding { event_id, seqs })
            } else {
                None
            }
        })
        .collect();
    shared.sort_by(|a, b| a.event_id.cmp(&b.event_id));
    report.findings.shared_event_ids = shared;

    report
}

/// Check every Signed Head under `trusted_keys` and against the chain, then require one to exist
/// and the one recorded by the head row to be present. Returns the highest signed `seq`.
fn verify_signed_heads(
    chain_id: &ProvLogChainId,
    rows: &[Value],
    trusted_keys: &[SigningPublicKey],
    hashes_by_seq: &HashMap<u64, EntryHash>,
    stamped_seq: Option<u64>,
    verified: &mut usize,
) -> Result<u64, ChainVerificationFailure> {
    let trusted_by_id: HashMap<SigningKeyId, &SigningPublicKey> =
        trusted_keys.iter().map(|key| (key.key_id(), key)).collect();
    let mut signed_seqs = BTreeSet::new();

    for (row_index, row) in rows.iter().enumerate() {
        let corrupt = |seq, reason| ChainVerificationFailure::CorruptSignedHeadRow {
            chain_id: chain_id.to_string(),
            row_index,
            seq,
            reason,
        };
        let head = decode_signed_head_row(row)
            .map_err(|err| corrupt(row.get("seq").and_then(Value::as_u64), err.to_string()))?;
        let statement = &head.statement;
        if statement.chain_id != *chain_id {
            return Err(corrupt(
                Some(statement.seq),
                format!(
                    "row chain_id {} does not match expected chain {chain_id}",
                    statement.chain_id
                ),
            ));
        }

        let trusted_key = trusted_by_id.get(&statement.key_id).ok_or_else(|| {
            ChainVerificationFailure::SignedHeadUntrustedKey {
                chain_id: chain_id.to_string(),
                seq: statement.seq,
                key_id: statement.key_id.to_hex(),
            }
        })?;
        head.verify_signature(trusted_key).map_err(|err| {
            ChainVerificationFailure::SignedHeadInvalidSignature {
                chain_id: chain_id.to_string(),
                seq: statement.seq,
                key_id: statement.key_id.to_hex(),
                reason: err.to_string(),
            }
        })?;

        let chain_hash = hashes_by_seq.get(&statement.seq);
        if chain_hash != Some(&statement.entry_hash) {
            return Err(ChainVerificationFailure::SignedHeadEntryMismatch {
                chain_id: chain_id.to_string(),
                seq: statement.seq,
                expected_entry_hash: chain_hash.map(EntryHash::to_hex),
                actual_entry_hash: statement.entry_hash.to_hex(),
            });
        }
        *verified += 1;
        signed_seqs.insert(statement.seq);
    }

    if let Some(seq) = stamped_seq.filter(|seq| !signed_seqs.contains(seq)) {
        return Err(ChainVerificationFailure::StampedHeadMissing {
            chain_id: chain_id.to_string(),
            seq,
        });
    }
    signed_seqs
        .last()
        .copied()
        .ok_or_else(|| ChainVerificationFailure::UnsignedChain {
            chain_id: chain_id.to_string(),
            entries: hashes_by_seq.len(),
        })
}
