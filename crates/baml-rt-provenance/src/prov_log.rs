// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! Tamper-evident Provenance Log format, chain identifiers, hashing, and large-value offload.
//!
//! See ADR-0002 (`docs/adr/0002-tamper-evident-provenance-log.md`).

use std::{
    collections::{HashMap, HashSet},
    str::FromStr,
};

use baml_rt_core::ids::{ActivityAnchorId, ContextId};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::{
    error::{ProvenanceError, Result},
    events::ProvEvent,
    payload_storage,
};

/// Domain-separation prefix for `entry_hash` v1 (ADR-0002 §2).
pub const PROV_LOG_HASH_VERSION_TAG: &[u8] = b"karakara-prov-log-v1\0";

/// Reserved chain identifier for Runner-level lifecycle events (`AgentBooted`, `AgentStopped`).
pub const LIFECYCLE_CHAIN_ID: &str = "lifecycle";

/// Namespace prefix for per-Context chains (`context/<context_id>`).
pub const CONTEXT_CHAIN_PREFIX: &str = "context/";

/// `prev_hash` for the genesis entry (`seq = 0`) of every chain: 32 zero bytes.
pub const GENESIS_PREV_HASH: EntryHash = EntryHash::ZERO;

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

pub(crate) fn encode_hex_stack(bytes: &[u8; 32]) -> [u8; 64] {
    let mut out = [0u8; 64];
    for (idx, &b) in bytes.iter().enumerate() {
        out[idx * 2] = HEX_LOWER[(b >> 4) as usize];
        out[idx * 2 + 1] = HEX_LOWER[(b & 0x0f) as usize];
    }
    out
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

/// Decode a 64-character lowercase hex string into raw 32 bytes.
pub(crate) fn decode_hex32(hex: &str) -> Result<[u8; 32]> {
    let bytes = hex.as_bytes();
    if bytes.len() != 64 {
        return Err(ProvenanceError::CorruptLogRow {
            reason: format!(
                "expected 64-char lowercase hex value, got {} bytes",
                bytes.len()
            ),
        });
    }
    let mut out = [0u8; 32];
    for (idx, chunk) in bytes.as_chunks::<2>().0.iter().enumerate() {
        let Some(hi) = hex_nibble(chunk[0]) else {
            return Err(ProvenanceError::CorruptLogRow {
                reason: format!("non-lowercase-hex byte in {hex:?}"),
            });
        };
        let Some(lo) = hex_nibble(chunk[1]) else {
            return Err(ProvenanceError::CorruptLogRow {
                reason: format!("non-lowercase-hex byte in {hex:?}"),
            });
        };
        out[idx] = (hi << 4) | lo;
    }
    Ok(out)
}

macro_rules! define_hex32_newtype {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name([u8; 32]);

        impl $name {
            pub const ZERO: Self = Self([0u8; 32]);

            #[must_use]
            pub const fn from_bytes(bytes: [u8; 32]) -> Self {
                Self(bytes)
            }

            #[must_use]
            pub const fn as_bytes(&self) -> &[u8; 32] {
                &self.0
            }

            pub fn parse_hex(hex: &str) -> Result<Self> {
                decode_hex32(hex).map(Self)
            }

            #[must_use]
            pub fn to_hex(&self) -> String {
                let buf = encode_hex_stack(&self.0);
                // Safety: `encode_hex_stack` writes only ASCII lowercase hex bytes.
                String::from_utf8(buf.to_vec()).expect("hex bytes are valid UTF-8")
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                let buf = encode_hex_stack(&self.0);
                let s = std::str::from_utf8(&buf).expect("hex bytes are valid UTF-8");
                f.write_str(s)
            }
        }

        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                let buf = encode_hex_stack(&self.0);
                let s = std::str::from_utf8(&buf).expect("hex bytes are valid UTF-8");
                write!(f, "{}({s})", stringify!($name))
            }
        }

        impl FromStr for $name {
            type Err = ProvenanceError;

            fn from_str(s: &str) -> Result<Self> {
                Self::parse_hex(s)
            }
        }

        impl Serialize for $name {
            fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
            where
                S: Serializer,
            {
                let buf = encode_hex_stack(&self.0);
                let s = std::str::from_utf8(&buf).expect("hex bytes are valid UTF-8");
                serializer.serialize_str(s)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                let raw = String::deserialize(deserializer)?;
                Self::parse_hex(&raw).map_err(serde::de::Error::custom)
            }
        }
    };
}

pub(crate) use define_hex32_newtype;

define_hex32_newtype!(
    /// SHA-256 digest of a stored canonical `event_json` body (`[u8; 32]` in memory, lowercase hex on wire/DB).
    EventHash
);

define_hex32_newtype!(
    /// SHA-256 hash-chain link digest for a Provenance Log entry (`[u8; 32]` in memory, lowercase hex on wire/DB).
    EntryHash
);

/// Namespaced Provenance Log chain identifier: `context/<context_id>` or `lifecycle`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct ProvLogChainId(String);

impl<'de> Deserialize<'de> for ProvLogChainId {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::try_from_raw(raw).map_err(serde::de::Error::custom)
    }
}

impl ProvLogChainId {
    #[must_use]
    pub fn context(context_id: &ContextId) -> Self {
        Self(format!("{CONTEXT_CHAIN_PREFIX}{}", context_id.as_str()))
    }

    #[must_use]
    pub fn lifecycle() -> Self {
        Self(LIFECYCLE_CHAIN_ID.to_string())
    }

    #[must_use]
    pub fn for_event(event: &ProvEvent) -> Self {
        match event.context_id_opt() {
            Some(ctx) => Self::context(ctx),
            None => Self::lifecycle(),
        }
    }

    pub fn try_from_raw(raw: impl Into<String>) -> Result<Self> {
        let raw = raw.into();
        if raw == LIFECYCLE_CHAIN_ID {
            return Ok(Self(raw));
        }
        if let Some(suffix) = raw.strip_prefix(CONTEXT_CHAIN_PREFIX)
            && !suffix.is_empty()
        {
            return Ok(Self(raw));
        }
        Err(ProvenanceError::CorruptLogRow {
            reason: format!("invalid chain_id {raw:?}"),
        })
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The Context this chain belongs to, or `None` for the lifecycle chain.
    #[must_use]
    pub fn context_id_str(&self) -> Option<&str> {
        self.0.strip_prefix(CONTEXT_CHAIN_PREFIX)
    }

    #[must_use]
    pub fn is_lifecycle(&self) -> bool {
        self.0 == LIFECYCLE_CHAIN_ID
    }
}

impl std::fmt::Display for ProvLogChainId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Content-addressed blob reference substituting an offloaded top-level `data` field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogBlobRef {
    pub sha256: String,
    pub bytes: u64,
}

/// One offloaded canonical JSON field body to store in `provenance_payload_blob`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OffloadedLogBlob {
    pub content_hash: String,
    pub body: String,
}

/// Canonical JSON text, event hash, and any offloaded blob bodies for one `ProvEvent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedLogEvent {
    pub event_json: String,
    pub event_hash: EventHash,
    pub offloaded_blobs: Vec<OffloadedLogBlob>,
}

/// One persisted row in `prov_log`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvLogEntry {
    pub chain_id: ProvLogChainId,
    pub seq: u64,
    pub event_id: ActivityAnchorId,
    pub event_json: String,
    pub event_hash: EventHash,
    pub prev_hash: EntryHash,
    pub entry_hash: EntryHash,
}

/// Latest committed head of one chain (`prov_log_head`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvLogHead {
    pub chain_id: ProvLogChainId,
    pub seq: u64,
    pub entry_hash: EntryHash,
    /// `seq` of the latest Signed Head; a signature is owed while it differs from `seq`.
    pub stamped_seq: Option<u64>,
}

/// Pending graph-projection marker (`prov_log_pending`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvLogPending {
    pub chain_id: ProvLogChainId,
    pub seq: u64,
    pub event_id: ActivityAnchorId,
}

/// Compute `event_hash = SHA-256(event_json_bytes)`.
#[must_use]
pub fn compute_event_hash(event_json: &str) -> EventHash {
    let digest: [u8; 32] = Sha256::digest(event_json.as_bytes()).into();
    EventHash::from_bytes(digest)
}

/// Compute `entry_hash` over the ADR-0002 v1 binary layout directly from raw 32-byte digests.
pub fn compute_entry_hash(
    chain_id: &ProvLogChainId,
    seq: u64,
    prev_hash: EntryHash,
    event_hash: EventHash,
) -> Result<EntryHash> {
    let chain_bytes = chain_id.as_str().as_bytes();
    let chain_len =
        u32::try_from(chain_bytes.len()).map_err(|_| ProvenanceError::CorruptLogRow {
            reason: format!(
                "chain_id byte length exceeds u32::MAX: {}",
                chain_bytes.len()
            ),
        })?;

    let mut hasher = Sha256::new();
    hasher.update(PROV_LOG_HASH_VERSION_TAG);
    hasher.update(chain_len.to_be_bytes());
    hasher.update(chain_bytes);
    hasher.update(seq.to_be_bytes());
    hasher.update(prev_hash.as_bytes());
    hasher.update(event_hash.as_bytes());
    Ok(EntryHash::from_bytes(hasher.finalize().into()))
}

fn validate_event_data_shape(root: &Value) -> Result<()> {
    let scope_map = root
        .as_object()
        .ok_or_else(|| ProvenanceError::CorruptLogRow {
            reason: "serialized ProvEvent is not a JSON object".to_string(),
        })?;
    if scope_map.len() != 1 {
        return Err(ProvenanceError::CorruptLogRow {
            reason: format!(
                "serialized ProvEvent must have 1 scope variant key, got {}",
                scope_map.len()
            ),
        });
    }
    let scope_val = scope_map
        .values()
        .next()
        .and_then(Value::as_object)
        .ok_or_else(|| ProvenanceError::CorruptLogRow {
            reason: "serialized ProvEvent scope body is not a JSON object".to_string(),
        })?;
    let data_map = scope_val
        .get("data")
        .and_then(Value::as_object)
        .ok_or_else(|| ProvenanceError::CorruptLogRow {
            reason: "serialized ProvEvent missing object `data` field".to_string(),
        })?;
    if data_map.len() != 1 {
        return Err(ProvenanceError::CorruptLogRow {
            reason: format!(
                "serialized ProvEventData must have 1 variant key, got {}",
                data_map.len()
            ),
        });
    }
    if data_map
        .values()
        .next()
        .and_then(Value::as_object)
        .is_none()
    {
        return Err(ProvenanceError::CorruptLogRow {
            reason: "serialized ProvEventData variant payload is not a JSON object".to_string(),
        });
    }
    Ok(())
}

fn data_variant_fields_mut(root: &mut Value) -> Result<&mut Map<String, Value>> {
    validate_event_data_shape(root)?;
    let fields = root
        .as_object_mut()
        .and_then(|m| m.values_mut().next())
        .and_then(Value::as_object_mut)
        .and_then(|m| m.get_mut("data"))
        .and_then(Value::as_object_mut)
        .and_then(|m| m.values_mut().next())
        .and_then(Value::as_object_mut)
        .ok_or_else(|| ProvenanceError::CorruptLogRow {
            reason: "validated ProvEventData payload became inaccessible".to_string(),
        })?;
    Ok(fields)
}

fn data_variant_fields_ref(root: &Value) -> Result<&Map<String, Value>> {
    validate_event_data_shape(root)?;
    let fields = root
        .as_object()
        .and_then(|m| m.values().next())
        .and_then(Value::as_object)
        .and_then(|m| m.get("data"))
        .and_then(Value::as_object)
        .and_then(|m| m.values().next())
        .and_then(Value::as_object)
        .ok_or_else(|| ProvenanceError::CorruptLogRow {
            reason: "validated ProvEventData payload became inaccessible".to_string(),
        })?;
    Ok(fields)
}

fn parse_blob_ref(value: &Value) -> Option<LogBlobRef> {
    let obj = value.as_object()?;
    if obj.len() != 2 {
        return None;
    }
    let sha256 = obj.get("$sha256")?.as_str()?;
    let bytes = obj.get("$bytes")?.as_u64()?;
    // Only fields whose canonical JSON exceeded PAYLOAD_OFFLOAD_THRESHOLD_BYTES are offloaded
    // (ADR-0002 §2), so smaller inline objects cannot be mistaken for blob references.
    if bytes <= payload_storage::PAYLOAD_OFFLOAD_THRESHOLD_BYTES as u64 {
        return None;
    }
    decode_hex32(sha256).ok()?;
    Some(LogBlobRef {
        sha256: sha256.to_string(),
        bytes,
    })
}

/// Encode a [`ProvEvent`] into canonical JSON text with large top-level `data` fields offloaded.
pub fn encode_event_for_log(event: &ProvEvent) -> Result<EncodedLogEvent> {
    let anchor = event.id().as_str().to_string();
    let mut value = serde_json::to_value(event).map_err(|e| ProvenanceError::InvalidEvent {
        activity_anchor: anchor.clone(),
        reason: format!("serialize event for provenance log: {e}"),
    })?;

    let mut offloaded_blobs = Vec::new();
    let mut seen_hashes = HashSet::new();
    {
        let fields = data_variant_fields_mut(&mut value)?;
        let mut keys: Vec<String> = fields.keys().cloned().collect();
        keys.sort();
        for key in keys {
            let Some(field_value) = fields.get_mut(&key) else {
                continue;
            };
            let canon = payload_storage::canonical_json_string(field_value).map_err(|e| {
                ProvenanceError::InvalidEvent {
                    activity_anchor: anchor.clone(),
                    reason: format!("canonical JSON for log field `{key}`: {e}"),
                }
            })?;
            if canon.len() > payload_storage::PAYLOAD_OFFLOAD_THRESHOLD_BYTES {
                let hash = payload_storage::sha256_hex_utf8(&canon);
                let bytes = canon.len();
                *field_value = json!({
                    "$sha256": hash,
                    "$bytes": bytes,
                });
                if seen_hashes.insert(hash.clone()) {
                    offloaded_blobs.push(OffloadedLogBlob {
                        content_hash: hash,
                        body: canon,
                    });
                }
            }
        }
    }

    let event_json = payload_storage::canonical_json_string(&value).map_err(|e| {
        ProvenanceError::InvalidEvent {
            activity_anchor: anchor,
            reason: format!("canonical JSON for provenance log event: {e}"),
        }
    })?;
    let event_hash = compute_event_hash(&event_json);
    Ok(EncodedLogEvent {
        event_json,
        event_hash,
        offloaded_blobs,
    })
}

/// Extract all top-level `data` blob references (`{"$sha256", "$bytes"}`) from stored `event_json`.
pub fn find_log_blob_refs(event_json: &str) -> Result<Vec<LogBlobRef>> {
    let root: Value =
        serde_json::from_str(event_json).map_err(|e| ProvenanceError::CorruptLogRow {
            reason: format!("parse event_json: {e}"),
        })?;
    let fields = data_variant_fields_ref(&root)?;
    let mut keys: Vec<&String> = fields.keys().collect();
    keys.sort();
    let mut refs = Vec::new();
    for key in keys {
        if let Some(field_val) = fields.get(key)
            && let Some(blob_ref) = parse_blob_ref(field_val)
        {
            refs.push(blob_ref);
        }
    }
    Ok(refs)
}

/// The event id inside the hashed text, `{"<variant>": {"id": ...}}`, if it has that shape.
pub(crate) fn logged_event_id(event_json: &str) -> Option<String> {
    let root: Value = serde_json::from_str(event_json).ok()?;
    let event = root.as_object()?.values().next()?;
    event.get("id")?.as_str().map(str::to_string)
}

/// Hydrate any offloaded top-level `data` fields from `blobs` and decode the [`ProvEvent`].
pub fn decode_event_from_log(
    event_json: &str,
    blobs: &HashMap<String, String>,
) -> Result<ProvEvent> {
    let mut root: Value =
        serde_json::from_str(event_json).map_err(|e| ProvenanceError::CorruptLogRow {
            reason: format!("parse event_json: {e}"),
        })?;
    {
        let fields = data_variant_fields_mut(&mut root)?;
        for field_val in fields.values_mut() {
            let Some(blob_ref) = parse_blob_ref(field_val) else {
                continue;
            };
            let body =
                blobs
                    .get(&blob_ref.sha256)
                    .ok_or_else(|| ProvenanceError::MissingLogBlob {
                        content_hash: blob_ref.sha256.clone(),
                    })?;
            if body.len() as u64 != blob_ref.bytes {
                return Err(ProvenanceError::CorruptLogBlob {
                    content_hash: blob_ref.sha256,
                    reason: format!(
                        "byte length mismatch: expected {}, got {}",
                        blob_ref.bytes,
                        body.len()
                    ),
                });
            }
            let actual_hash = payload_storage::sha256_hex_utf8(body);
            if actual_hash != blob_ref.sha256 {
                return Err(ProvenanceError::CorruptLogBlob {
                    content_hash: blob_ref.sha256,
                    reason: format!("sha256 mismatch: actual {actual_hash}"),
                });
            }
            let parsed_field: Value =
                serde_json::from_str(body).map_err(|e| ProvenanceError::CorruptLogBlob {
                    content_hash: blob_ref.sha256,
                    reason: format!("invalid JSON body: {e}"),
                })?;
            *field_val = parsed_field;
        }
    }
    serde_json::from_value(root).map_err(|e| ProvenanceError::CorruptLogRow {
        reason: format!("decode ProvEvent from log entry: {e}"),
    })
}
