// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! Reads the chains behind a Provenance Export, checks them and has them signed.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use baml_rt_core::clock_events;

use super::{SurrealProvenanceStore, decode_log_entry_row, decode_signed_head_row};
use crate::{
    error::{ProvenanceError, Result},
    prov_export::{ExportChain, ExportEntry, LoggedEventView, ProvExportScope, render_export},
    prov_log::{ProvLogChainId, find_log_blob_refs},
    prov_log_verify::{RawBlobRow, SignatureCheck, verify_chain_raw},
    signed_head::{HeadSigningIdentity, SigningPublicKey},
};

/// A chain that passed verification, with its blob bodies.
struct VerifiedChain {
    chain: ExportChain,
    blobs: HashMap<String, String>,
}

impl SurrealProvenanceStore {
    /// Produce a signed Provenance Export of a Context, or of one Task in it.
    ///
    /// Refused when no signer is installed, and when the stored log fails verification: a fresh
    /// signature must not vouch for a log that was changed.
    pub async fn export_provenance(&self, scope: &ProvExportScope) -> Result<String> {
        let identity = self
            .head_signing_identity()
            .ok_or(ProvenanceError::ExportNeedsSigning)?;
        let not_found = || ProvenanceError::ExportScopeNotFound {
            context_id: scope.context_id.clone(),
            task_id: scope.task_id.clone(),
        };
        let mut trusted = vec![identity.signer().public_key()];
        // Keys used before a rotation. This check is against damage and careless edits; whoever
        // receives the export supplies their own trusted keys.
        trusted.extend(
            self.read_signing_keys()
                .await?
                .into_iter()
                .map(|record| record.public_key),
        );

        let context_chain = scope.chain_id();
        let mut context = self
            .read_verified_chain(&identity, &context_chain, &trusted)
            .await?
            .ok_or_else(not_found)?;

        let views = context
            .chain
            .entries
            .iter()
            .map(|item| {
                LoggedEventView::parse(&item.entry.event_json, &context.blobs).ok_or_else(|| {
                    ProvenanceError::CorruptLogRow {
                        reason: format!(
                            "{context_chain} entry {} has an unexpected event shape",
                            item.entry.seq
                        ),
                    }
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let in_task = |view: &LoggedEventView| {
            scope
                .task_id
                .as_deref()
                .is_none_or(|task_id| view.belongs_to_task(task_id))
        };
        // Ownership events name no Task, so they are included for the Agents that took part in it.
        let agents: BTreeSet<String> = views
            .iter()
            .filter(|view| in_task(view))
            .filter_map(LoggedEventView::participant)
            .collect();
        if !views.iter().any(in_task) {
            return Err(not_found());
        }
        let mut boots = BTreeSet::new();
        for (item, view) in context.chain.entries.iter_mut().zip(&views) {
            item.disclosed = in_task(view)
                || view
                    .ownership()
                    .is_some_and(|(agent, _)| agents.contains(&agent));
            if item.disclosed {
                boots.extend(view.executed_boot());
            }
        }

        let mut exported = vec![context];
        if !boots.is_empty()
            && let Some(lifecycle) = self
                .read_verified_chain(&identity, &ProvLogChainId::lifecycle(), &trusted)
                .await?
        {
            exported.extend(select_boots(lifecycle, &boots));
        }

        let mut blobs = BTreeMap::new();
        for VerifiedChain {
            chain,
            blobs: bodies,
        } in &exported
        {
            for item in chain.entries.iter().filter(|item| item.disclosed) {
                for blob_ref in find_log_blob_refs(&item.entry.event_json)? {
                    if let Some(body) = bodies.get(&blob_ref.sha256) {
                        blobs.insert(blob_ref.sha256, body.clone());
                    }
                }
            }
        }
        let chains: Vec<ExportChain> = exported.into_iter().map(|part| part.chain).collect();
        render_export(
            &identity,
            scope,
            baml_rt_core::now_unix_ms(clock_events::PROVENANCE_EVENT),
            &chains,
            &blobs,
        )
        .await
    }

    /// Sign the chain if it owes a signature, then read and verify it. `None` if it has no entries.
    async fn read_verified_chain(
        &self,
        identity: &HeadSigningIdentity,
        chain_id: &ProvLogChainId,
        trusted: &[SigningPublicKey],
    ) -> Result<Option<VerifiedChain>> {
        self.sign_owed_head(identity, chain_id).await?;
        let snapshot = self.read_raw_chain_snapshot(chain_id.as_str()).await?;
        if snapshot.entries.is_empty()
            && snapshot.heads.is_empty()
            && snapshot.signed_heads.is_empty()
            && snapshot.pending.is_empty()
        {
            return Ok(None);
        }
        let report = verify_chain_raw(
            chain_id.as_str(),
            &snapshot,
            SignatureCheck::Required(trusted),
        );
        if let Some(failure) = report.failure {
            return Err(ProvenanceError::ExportLogInvalid {
                chain_id: chain_id.to_string(),
                reason: failure.to_string(),
            });
        }
        let entries = snapshot
            .entries
            .iter()
            .map(|row| {
                Ok(ExportEntry {
                    entry: decode_log_entry_row(row)?,
                    disclosed: false,
                })
            })
            .collect::<Result<_>>()?;
        let signed_heads = snapshot
            .signed_heads
            .iter()
            .map(decode_signed_head_row)
            .collect::<Result<_>>()?;
        let blobs = snapshot
            .blobs
            .into_iter()
            .filter_map(|(hash, row)| match row {
                RawBlobRow::Body(body) => Some((hash, body)),
                RawBlobRow::CorruptBody { .. } => None,
            })
            .collect();
        Ok(Some(VerifiedChain {
            chain: ExportChain {
                entries,
                signed_heads,
            },
            blobs,
        }))
    }
}

/// Cut the lifecycle chain down to the wanted boots and the hashes that tie them to a Signed Head.
/// Other Agents' boots stay out of the file. `None` if no wanted boot is in the log or
/// none is covered by a Signed Head.
fn select_boots(mut lifecycle: VerifiedChain, boots: &BTreeSet<String>) -> Option<VerifiedChain> {
    let chain = &mut lifecycle.chain;
    for item in &mut chain.entries {
        item.disclosed = boots.contains(item.entry.event_id.as_str());
    }
    let mut wanted = chain.entries.iter().filter(|item| item.disclosed);
    let first = wanted.next()?.entry.seq;
    let last = wanted.next_back().map_or(first, |item| item.entry.seq);
    // Heads are in `seq` order.
    let signed = chain
        .signed_heads
        .iter()
        .map(|head| head.statement.seq)
        .find(|seq| *seq >= last)?;
    chain
        .entries
        .retain(|item| (first..=signed).contains(&item.entry.seq));
    chain
        .signed_heads
        .retain(|head| head.statement.seq == signed);
    Some(lifecycle)
}
