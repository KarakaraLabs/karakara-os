// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! Harvest BAML function signatures from BAML v1 IR for TypeScript declaration generation.
//!
//! Uses [`BamlIr`] (extracted from the BAML v1 compiler database) as the sole type authority;
//! no BAML source text parsing.

use std::path::Path;

use baml_rt_core::{BamlFunctionId, VariantPhase};
use baml_rt_tools::{
    FunctionPlanBinding, FunctionRole, SessionPlanFunctionsMap, SessionPlanTypeName,
};

use crate::builder::{
    baml_ir::{BamlIr, BamlType, BamlUnionView},
    error::Result,
};

/// Compile a `baml_src/` directory on BAML v1 and extract its full program IR.
pub fn extract_baml_signatures_from_dir(baml_src: &Path) -> Result<BamlIr> {
    BamlIr::from_directory(baml_src)
}

/// Collect ALL session plan type names from a (possibly union) return type.
///
/// Returns every class/alias name ending with `"SessionPlan"` found at any depth.
/// For single-tool functions the result has length 1; for polymorphic functions (union
/// returns with multiple session plan types) the result has length >1.
pub fn session_plan_type_names_from_ir(ty: &BamlType) -> Vec<SessionPlanTypeName> {
    match ty {
        BamlType::Class(name) | BamlType::TypeAlias(name) => {
            if name.ends_with("SessionPlan") {
                vec![SessionPlanTypeName::new(name.clone()).unwrap()]
            } else {
                vec![]
            }
        }
        BamlType::Optional(_) | BamlType::Union(_) => match ty.union_view() {
            Some(BamlUnionView::Optional(inner)) => session_plan_type_names_from_ir(inner),
            Some(BamlUnionView::OneOf(variants) | BamlUnionView::OneOfOptional(variants)) => {
                variants
                    .into_iter()
                    .flat_map(session_plan_type_names_from_ir)
                    .collect()
            }
            _ => vec![],
        },
        _ => vec![],
    }
}

/// Build a map from BAML function name to candidate session plan type names.
///
/// Every function whose return type is (or wraps) one or more classes ending with
/// `"SessionPlan"` gets an entry. Length 1 = single-tool. Length >1 = polymorphic Open.
pub fn session_plan_functions_map(ir: &BamlIr) -> SessionPlanFunctionsMap {
    let mut map = SessionPlanFunctionsMap::new();
    for (name, func_sig) in &ir.functions {
        let plan_types = session_plan_type_names_from_ir(&func_sig.output);
        if !plan_types.is_empty() {
            map.insert(name.clone(), plan_types);
        }
    }
    map
}

/// Enriched session plan manifest with role annotations for each function.
pub type SessionPlanManifest = std::collections::HashMap<String, FunctionPlanBinding>;

/// Build an enriched manifest that annotates each session-plan function with its role.
///
/// Root functions are user-authored (present in the raw IR). Generated phase functions
/// (`__entry`, `__active__`, `__consume__`, and legacy `__select` / `__act__` / `__continue__`) are annotated by suffix pattern.
pub fn session_plan_manifest(ir: &BamlIr) -> SessionPlanManifest {
    let mut manifest = SessionPlanManifest::new();

    for (name, func_sig) in &ir.functions {
        let plan_types = session_plan_type_names_from_ir(&func_sig.output);
        if plan_types.is_empty() {
            continue;
        }

        let role = infer_function_role(name);
        manifest.insert(name.clone(), FunctionPlanBinding { plan_types, role });
    }

    manifest
}

/// Infer the `FunctionRole` from naming convention.
fn infer_function_role(name: &str) -> FunctionRole {
    match BamlFunctionId::parse(name).phase() {
        Some(VariantPhase::Consume { .. }) => FunctionRole::Consume,
        Some(VariantPhase::Entry | VariantPhase::Select) => FunctionRole::Entry,
        Some(
            VariantPhase::Active { .. } | VariantPhase::Act { .. } | VariantPhase::Continue { .. },
        ) => FunctionRole::Active,
        None => FunctionRole::Root,
    }
}
