// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! Narrow trait for serving signed Provenance Exports.

use std::error::Error;

use thiserror::Error;

/// Media type of a Provenance Export (JSON Lines).
pub const PROVENANCE_EXPORT_CONTENT_TYPE: &str = "application/jsonl";

#[derive(Debug, Error)]
pub enum ProvenanceExportError {
    /// The Provenance Log holds nothing for the Context or Task.
    #[error("{0}")]
    NotFound(String),
    /// The Runner does not sign, so it has nothing to prove an export with.
    #[error("{0}")]
    SigningDisabled(String),
    #[error(transparent)]
    Other(Box<dyn Error + Send + Sync>),
}

/// Produces the signed export of a Context, or of one Task in it.
#[async_trait::async_trait]
pub trait ProvenanceExportService: Send + Sync {
    async fn export(
        &self,
        context_id: &str,
        task_id: Option<&str>,
    ) -> Result<String, ProvenanceExportError>;
}

/// Query parameters of `GET /contexts/{context_id}/provenance-export`.
#[derive(Debug, Clone, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub struct ProvenanceExportQueryParams {
    /// Export only this Task. Events of other Tasks appear as hashes.
    pub task_id: Option<String>,
}
