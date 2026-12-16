// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! Signed Provenance Export service.

use std::sync::Arc;

use baml_rt_api::ProvenanceExportError;
use baml_rt_provenance::{ProvExportScope, ProvenanceError, SurrealProvenanceStore};

pub(crate) struct ProvenanceExportServiceImpl {
    store: Arc<SurrealProvenanceStore>,
}

impl ProvenanceExportServiceImpl {
    pub(crate) fn new(store: Arc<SurrealProvenanceStore>) -> Self {
        Self { store }
    }
}

#[async_trait::async_trait]
impl baml_rt_api::ProvenanceExportService for ProvenanceExportServiceImpl {
    async fn export(
        &self,
        context_id: &str,
        task_id: Option<&str>,
    ) -> Result<String, ProvenanceExportError> {
        let scope = ProvExportScope {
            context_id: context_id.to_string(),
            task_id: task_id.map(str::to_string),
        };
        self.store
            .export_provenance(&scope)
            .await
            .map_err(|error| match error {
                ProvenanceError::ExportScopeNotFound { .. } => {
                    ProvenanceExportError::NotFound(error.to_string())
                }
                ProvenanceError::ExportNeedsSigning => {
                    ProvenanceExportError::SigningDisabled(error.to_string())
                }
                other => ProvenanceExportError::Other(Box::new(other)),
            })
    }
}
