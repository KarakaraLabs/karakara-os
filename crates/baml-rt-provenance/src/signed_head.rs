// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! Signed Heads for the Provenance Log: signed layout, signer interface, and key-file signer.
//!
//! See ADR-0002 §5 (`docs/adr/0002-tamper-evident-provenance-log.md`).

use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::Path,
    str::FromStr,
    sync::Arc,
};

use async_trait::async_trait;
use baml_rt_core::clock_events;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    error::{ProvenanceError, Result},
    prov_log::{EntryHash, ProvLogChainId, decode_hex32, define_hex32_newtype, encode_hex_stack},
};

/// Domain-separation prefix for Signed Head signatures v1 (ADR-0002 §5).
pub const PROV_HEAD_SIGNATURE_VERSION_TAG: &[u8] = b"karakara-prov-head-v1\0";

/// Default key file name inside the Runner's state directory.
pub const SIGNING_KEY_FILE_NAME: &str = "provenance-signing.key";

define_hex32_newtype!(
    /// SHA-256 of a raw public key, naming the key that made a Signed Head.
    SigningKeyId
);

define_hex32_newtype!(
    /// Raw 32-byte Ed25519 public key (lowercase hex on wire/DB).
    SigningPublicKey
);

impl SigningPublicKey {
    #[must_use]
    pub fn key_id(&self) -> SigningKeyId {
        SigningKeyId::from_bytes(Sha256::digest(self.as_bytes()).into())
    }
}

/// Raw 64-byte Ed25519 signature (lowercase hex on wire/DB).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct HeadSignature([u8; 64]);

impl HeadSignature {
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 64]) -> Self {
        Self(bytes)
    }

    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 64] {
        &self.0
    }

    pub fn parse_hex(hex: &str) -> Result<Self> {
        let (r, s) = hex
            .split_at_checked(64)
            .ok_or_else(|| ProvenanceError::CorruptLogRow {
                reason: format!(
                    "expected 128-char lowercase hex signature, got {} bytes",
                    hex.len()
                ),
            })?;
        let mut out = [0u8; 64];
        out[..32].copy_from_slice(&decode_hex32(r)?);
        out[32..].copy_from_slice(&decode_hex32(s)?);
        Ok(Self(out))
    }
}

impl std::fmt::Display for HeadSignature {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl std::fmt::Debug for HeadSignature {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HeadSignature({self})")
    }
}

/// Signature algorithm of a Signed Head.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureAlg {
    Ed25519,
}

impl SignatureAlg {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ed25519 => "ed25519",
        }
    }
}

impl FromStr for SignatureAlg {
    type Err = ProvenanceError;

    fn from_str(raw: &str) -> Result<Self> {
        match raw {
            "ed25519" => Ok(Self::Ed25519),
            other => Err(ProvenanceError::CorruptLogRow {
                reason: format!("unknown signature algorithm {other:?}"),
            }),
        }
    }
}

/// What a Signed Head states: at `signed_at_ms`, `chain_id` ended in `entry_hash` at `seq`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadStatement {
    pub chain_id: ProvLogChainId,
    pub seq: u64,
    pub entry_hash: EntryHash,
    pub signed_at_ms: u64,
    pub runner_id: String,
    pub key_id: SigningKeyId,
    pub alg: SignatureAlg,
}

impl HeadStatement {
    /// Bytes the signature covers, in the ADR-0002 §5 v1 layout.
    pub fn signing_bytes(&self) -> Result<Vec<u8>> {
        let mut out = PROV_HEAD_SIGNATURE_VERSION_TAG.to_vec();
        push_str(&mut out, self.chain_id.as_str())?;
        out.extend_from_slice(&self.seq.to_be_bytes());
        out.extend_from_slice(self.entry_hash.as_bytes());
        out.extend_from_slice(&self.signed_at_ms.to_be_bytes());
        push_str(&mut out, &self.runner_id)?;
        out.extend_from_slice(self.key_id.as_bytes());
        push_str(&mut out, self.alg.as_str())?;
        Ok(out)
    }
}

fn push_str(out: &mut Vec<u8>, value: &str) -> Result<()> {
    let len = u32::try_from(value.len()).map_err(|_| ProvenanceError::HeadSigning {
        reason: format!("string field exceeds u32::MAX bytes: {}", value.len()),
    })?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(value.as_bytes());
    Ok(())
}

/// One persisted row in `prov_signed_head`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedHead {
    pub statement: HeadStatement,
    pub signature: HeadSignature,
}

impl SignedHead {
    /// Check the signature against `public_key`. Whether that key is trusted, and whether the
    /// chain really holds this entry, is for the caller to decide.
    pub fn verify_signature(&self, public_key: &SigningPublicKey) -> Result<()> {
        let invalid = |reason: String| ProvenanceError::InvalidHeadSignature {
            chain_id: self.statement.chain_id.as_str().to_string(),
            seq: self.statement.seq,
            reason,
        };
        if public_key.key_id() != self.statement.key_id {
            return Err(invalid(format!(
                "signed by key {}, checked against key {}",
                self.statement.key_id,
                public_key.key_id()
            )));
        }
        let SignatureAlg::Ed25519 = self.statement.alg;
        let key = VerifyingKey::from_bytes(public_key.as_bytes())
            .map_err(|e| invalid(format!("malformed public key: {e}")))?;
        key.verify_strict(
            &self.statement.signing_bytes()?,
            &Signature::from_bytes(self.signature.as_bytes()),
        )
        .map_err(|e| invalid(e.to_string()))
    }
}

/// One persisted row in `prov_signing_key`. A convenience listing, not a source of trust.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SigningKeyRecord {
    pub key_id: SigningKeyId,
    pub alg: SignatureAlg,
    pub public_key: SigningPublicKey,
    pub first_used_at_ms: u64,
}

/// Signs heads with one key. Async so that a KMS or HSM can implement it.
#[async_trait]
pub trait HeadSigner: Send + Sync {
    fn alg(&self) -> SignatureAlg;

    fn public_key(&self) -> SigningPublicKey;

    async fn sign(&self, message: &[u8]) -> Result<HeadSignature>;
}

/// The signer and Runner identity a store puts on the heads it signs.
#[derive(Clone)]
pub struct HeadSigningIdentity {
    signer: Arc<dyn HeadSigner>,
    runner_id: String,
}

impl HeadSigningIdentity {
    #[must_use]
    pub fn new(signer: Arc<dyn HeadSigner>, runner_id: impl Into<String>) -> Self {
        Self {
            signer,
            runner_id: runner_id.into(),
        }
    }

    pub(crate) fn runner_id(&self) -> &str {
        &self.runner_id
    }

    pub(crate) fn signer(&self) -> &dyn HeadSigner {
        self.signer.as_ref()
    }

    pub(crate) async fn sign_head(
        &self,
        chain_id: &ProvLogChainId,
        seq: u64,
        entry_hash: EntryHash,
    ) -> Result<SignedHead> {
        let statement = HeadStatement {
            chain_id: chain_id.clone(),
            seq,
            entry_hash,
            signed_at_ms: baml_rt_core::now_unix_ms(clock_events::PROVENANCE_EVENT),
            runner_id: self.runner_id.clone(),
            key_id: self.signer.public_key().key_id(),
            alg: self.signer.alg(),
        };
        let signature = self.signer.sign(&statement.signing_bytes()?).await?;
        Ok(SignedHead {
            statement,
            signature,
        })
    }
}

/// [`HeadSigner`] holding an Ed25519 key read from a file of 32 raw seed bytes.
pub struct KeyFileSigner {
    key: SigningKey,
}

impl KeyFileSigner {
    /// Read an existing 32-byte Ed25519 seed file at `path` without creating one when missing.
    pub fn load_existing(path: &Path) -> Result<Self> {
        let file_error = |source: io::Error| ProvenanceError::SigningKeyFile {
            path: path.to_path_buf(),
            source,
        };
        let bytes = fs::read(path).map_err(file_error)?;
        Self::from_seed_bytes(path, &bytes)
    }

    /// Read the key at `path`, or create it with mode 0600 when the file does not exist.
    ///
    /// A file of the wrong size is an error, never replaced: a silently minted key would leave
    /// the operator signing under a key no verifier trusts.
    pub fn load_or_create(path: &Path) -> Result<Self> {
        let file_error = |source: io::Error| ProvenanceError::SigningKeyFile {
            path: path.to_path_buf(),
            source,
        };
        match fs::read(path) {
            Ok(bytes) => Self::from_seed_bytes(path, &bytes),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let mut seed = [0u8; 32];
                getrandom::fill(&mut seed).map_err(|e| ProvenanceError::HeadSigning {
                    reason: format!("generate signing key: {e}"),
                })?;
                write_new_key(path, &seed).map_err(file_error)?;
                let signer = Self {
                    key: SigningKey::from_bytes(&seed),
                };
                tracing::info!(
                    path = %path.display(),
                    key_id = %signer.public_key().key_id(),
                    "created provenance signing key"
                );
                Ok(signer)
            }
            Err(error) => Err(file_error(error)),
        }
    }

    fn from_seed_bytes(path: &Path, bytes: &[u8]) -> Result<Self> {
        let file_error = |source: io::Error| ProvenanceError::SigningKeyFile {
            path: path.to_path_buf(),
            source,
        };
        let seed: [u8; 32] = bytes.try_into().map_err(|_| {
            file_error(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("expected a 32-byte seed, found {} bytes", bytes.len()),
            ))
        })?;
        warn_if_readable_by_others(path).map_err(file_error)?;
        Ok(Self {
            key: SigningKey::from_bytes(&seed),
        })
    }
}

#[async_trait]
impl HeadSigner for KeyFileSigner {
    fn alg(&self) -> SignatureAlg {
        SignatureAlg::Ed25519
    }

    fn public_key(&self) -> SigningPublicKey {
        SigningPublicKey::from_bytes(self.key.verifying_key().to_bytes())
    }

    async fn sign(&self, message: &[u8]) -> Result<HeadSignature> {
        Ok(HeadSignature::from_bytes(self.key.sign(message).to_bytes()))
    }
}

/// Write-then-rename, so a crash never leaves a truncated key behind.
fn write_new_key(path: &Path, seed: &[u8; 32]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("{}.tmp", Uuid::new_v4().simple()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = options
        .open(&tmp)
        .and_then(|mut file| {
            file.write_all(seed)?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&tmp, path));
    if written.is_err()
        && let Err(error) = fs::remove_file(&tmp)
        && error.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(path = %tmp.display(), %error, "could not remove temporary signing key");
    }
    written
}

/// Only a warning: a mounted secret often has a group-readable mode the operator cannot change.
#[cfg(unix)]
fn warn_if_readable_by_others(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let mode = fs::metadata(path)?.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        tracing::warn!(
            path = %path.display(),
            mode = format!("{mode:o}"),
            "provenance signing key is accessible to other users; expected mode 600"
        );
    }
    Ok(())
}

#[cfg(not(unix))]
fn warn_if_readable_by_others(_path: &Path) -> io::Result<()> {
    Ok(())
}
