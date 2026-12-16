// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! SurrealDB persistence and periodic signing of Signed Heads (`prov_signed_head`,
//! `prov_signing_key`).

use std::{sync::PoisonError, time::Duration};

use baml_rt_core::clock_events;
use serde_json::Value;

use super::{
    SurrealProvenanceStore,
    helpers::{check_and_take_zero, map_surreal_error},
    prov_log::{required_str, required_u64},
};
use crate::{
    error::{ProvenanceError, Result},
    prov_log::{EntryHash, ProvLogChainId},
    signed_head::{
        HeadSignature, HeadSigningIdentity, HeadStatement, SignedHead, SigningKeyId,
        SigningKeyRecord, SigningPublicKey,
    },
    surreal_tables::{TBL_PROV_LOG_HEAD, TBL_PROV_SIGNED_HEAD, TBL_PROV_SIGNING_KEY},
};

/// Result of one pass over the chains that owed a signature.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HeadSweepOutcome {
    pub signed: usize,
    /// Chains left unsigned by an error; the next pass tries them again.
    pub failed: usize,
}

/// Insert one Signed Head. Shares `$chain_id`, `$seq` and `$entry_hash` with the append
/// transaction; [`signed_head_binds`] supplies the rest.
pub(super) fn create_signed_head_sql() -> String {
    format!(
        "CREATE type::record('{TBL_PROV_SIGNED_HEAD}', [$chain_id, $seq]) CONTENT {{ \
            chain_id: $chain_id, \
            seq: $seq, \
            entry_hash: $entry_hash, \
            signed_at_ms: $head_signed_at_ms, \
            runner_id: $head_runner_id, \
            key_id: $head_key_id, \
            alg: $head_alg, \
            signature: $head_signature \
        }} RETURN NONE;\n"
    )
}

pub(super) fn signed_head_binds(head: &SignedHead) -> [(&'static str, Value); 5] {
    let statement = &head.statement;
    [
        ("head_signed_at_ms", Value::from(statement.signed_at_ms)),
        ("head_runner_id", Value::from(statement.runner_id.clone())),
        ("head_key_id", Value::from(statement.key_id.to_hex())),
        ("head_alg", Value::from(statement.alg.as_str())),
        ("head_signature", Value::from(head.signature.to_string())),
    ]
}

pub(crate) fn decode_signed_head_row(row: &Value) -> Result<SignedHead> {
    let text = |field: &str| required_str(row, field, TBL_PROV_SIGNED_HEAD);
    Ok(SignedHead {
        statement: HeadStatement {
            chain_id: ProvLogChainId::try_from_raw(text("chain_id")?)?,
            seq: required_u64(row, "seq", TBL_PROV_SIGNED_HEAD)?,
            entry_hash: EntryHash::parse_hex(text("entry_hash")?)?,
            signed_at_ms: required_u64(row, "signed_at_ms", TBL_PROV_SIGNED_HEAD)?,
            runner_id: text("runner_id")?.to_string(),
            key_id: SigningKeyId::parse_hex(text("key_id")?)?,
            alg: text("alg")?.parse()?,
        },
        signature: HeadSignature::parse_hex(text("signature")?)?,
    })
}

fn decode_signing_key_row(row: &Value) -> Result<SigningKeyRecord> {
    let text = |field: &str| required_str(row, field, TBL_PROV_SIGNING_KEY);
    Ok(SigningKeyRecord {
        key_id: SigningKeyId::parse_hex(text("key_id")?)?,
        alg: text("alg")?.parse()?,
        public_key: SigningPublicKey::parse_hex(text("public_key")?)?,
        first_used_at_ms: required_u64(row, "first_used_at_ms", TBL_PROV_SIGNING_KEY)?,
    })
}

impl SurrealProvenanceStore {
    /// Record the signer's public key, then sign heads with it from now on.
    ///
    /// Until this is called the store appends to the log without signing, and every chain stays
    /// owed a signature.
    pub async fn install_head_signer(&self, identity: HeadSigningIdentity) -> Result<()> {
        let public_key = identity.signer().public_key();
        let sql = format!(
            "UPSERT type::record('{TBL_PROV_SIGNING_KEY}', $key_id) SET \
                key_id = $key_id, \
                alg = $alg, \
                public_key = $public_key, \
                first_used_at_ms = first_used_at_ms ?? $now_ms \
             RETURN NONE;"
        );
        self.run_operational_write(
            &sql,
            vec![
                ("key_id", Value::from(public_key.key_id().to_hex())),
                ("alg", Value::from(identity.signer().alg().as_str())),
                ("public_key", Value::from(public_key.to_hex())),
                (
                    "now_ms",
                    Value::from(baml_rt_core::now_unix_ms(clock_events::PROVENANCE_EVENT)),
                ),
            ],
        )
        .await?;
        *self
            .head_signing
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(identity);
        Ok(())
    }

    pub(super) fn head_signing_identity(&self) -> Option<HeadSigningIdentity> {
        self.head_signing
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Sign the head an append is about to create.
    ///
    /// A signer failure does not reject the event: it is logged unsigned, and the chain stays
    /// owed a signature for the periodic sweep.
    pub(super) async fn sign_head_for_append(
        &self,
        chain_id: &ProvLogChainId,
        seq: u64,
        entry_hash: EntryHash,
    ) -> Option<SignedHead> {
        let identity = self.head_signing_identity()?;
        match identity.sign_head(chain_id, seq, entry_hash).await {
            Ok(head) => Some(head),
            Err(error) => {
                tracing::error!(
                    %chain_id,
                    seq,
                    %error,
                    "could not sign the head that ends a Task; leaving it to the periodic sweep"
                );
                None
            }
        }
    }

    /// Sign every chain whose head has moved since its last Signed Head.
    ///
    /// One chain failing does not stop the others: it is counted, logged and tried again on the
    /// next pass.
    pub async fn sign_owed_heads(&self) -> Result<HeadSweepOutcome> {
        let identity =
            self.head_signing_identity()
                .ok_or_else(|| ProvenanceError::HeadSigning {
                    reason: "no head signer installed".to_string(),
                })?;
        let sql = format!("SELECT chain_id FROM {TBL_PROV_LOG_HEAD} WHERE stamped_seq != seq");
        let response = self.db().query(&sql).await.map_err(map_surreal_error)?;
        let rows: Vec<Value> = check_and_take_zero(response, map_surreal_error)?;

        let mut outcome = HeadSweepOutcome::default();
        for row in &rows {
            let signed = match required_str(row, "chain_id", TBL_PROV_LOG_HEAD)
                .and_then(ProvLogChainId::try_from_raw)
            {
                Ok(chain_id) => self.sign_owed_head(&identity, &chain_id).await,
                Err(error) => Err(error),
            };
            match signed {
                Ok(true) => outcome.signed += 1,
                Ok(false) => {}
                Err(error) => {
                    outcome.failed += 1;
                    tracing::error!(chain = %row, %error, "could not sign provenance log head");
                }
            }
        }
        Ok(outcome)
    }

    /// Returns `false` when the chain owes no signature, for example because an append signed it
    /// after the sweep listed it.
    pub(super) async fn sign_owed_head(
        &self,
        identity: &HeadSigningIdentity,
        chain_id: &ProvLogChainId,
    ) -> Result<bool> {
        // The append lane: an append moving the same head row would conflict with this write.
        let lane =
            self.shared_write_lanes[self.shared_write_lane(chain_id.context_id_str())].clone();
        let _guard = lane.lock().await;

        let Some(head) = self.read_log_head(chain_id).await? else {
            return Ok(false);
        };
        if head.stamped_seq == Some(head.seq) {
            return Ok(false);
        }
        let signed = identity
            .sign_head(chain_id, head.seq, head.entry_hash)
            .await?;
        let create_signed_head = create_signed_head_sql();
        let sql = format!(
            "BEGIN;\n\
             {create_signed_head}\
             UPDATE type::record('{TBL_PROV_LOG_HEAD}', $chain_id) \
             SET stamped_seq = $seq WHERE seq = $seq RETURN NONE;\n\
             COMMIT;"
        );
        let mut query = self
            .db()
            .query(&sql)
            .bind(("chain_id", chain_id.as_str().to_string()))
            .bind(("seq", Value::from(head.seq)))
            .bind(("entry_hash", head.entry_hash.to_hex()));
        for (name, value) in signed_head_binds(&signed) {
            query = query.bind((name, value));
        }
        query
            .await
            .and_then(surrealdb::IndexedResults::check)
            .map_err(map_surreal_error)?;
        Ok(true)
    }

    /// Run [`Self::sign_owed_heads`] now and then every `interval`, until dropped.
    pub async fn run_head_signing_sweep(&self, interval: Duration) {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            match self.sign_owed_heads().await {
                Ok(HeadSweepOutcome { signed, failed }) if signed + failed > 0 => {
                    tracing::debug!(signed, failed, "provenance head signing sweep");
                }
                Ok(_) => {}
                Err(error) => tracing::error!(%error, "provenance head signing sweep failed"),
            }
        }
    }

    /// Read all Signed Heads for `chain_id`, ordered by `seq ASC`.
    pub async fn read_signed_heads(&self, chain_id: &ProvLogChainId) -> Result<Vec<SignedHead>> {
        let sql = format!(
            "SELECT chain_id, seq, entry_hash, signed_at_ms, runner_id, key_id, alg, signature \
             FROM {TBL_PROV_SIGNED_HEAD} WHERE chain_id = $chain_id ORDER BY seq ASC"
        );
        let response = self
            .db()
            .query(&sql)
            .bind(("chain_id", chain_id.as_str().to_string()))
            .await
            .map_err(map_surreal_error)?;
        let rows: Vec<Value> = check_and_take_zero(response, map_surreal_error)?;
        rows.iter().map(decode_signed_head_row).collect()
    }

    /// Read every public key this store has signed with, oldest first.
    pub async fn read_signing_keys(&self) -> Result<Vec<SigningKeyRecord>> {
        let sql = format!(
            "SELECT key_id, alg, public_key, first_used_at_ms \
             FROM {TBL_PROV_SIGNING_KEY} ORDER BY first_used_at_ms ASC"
        );
        let response = self.db().query(&sql).await.map_err(map_surreal_error)?;
        let rows: Vec<Value> = check_and_take_zero(response, map_surreal_error)?;
        rows.iter().map(decode_signing_key_row).collect()
    }
}
