// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! Print [`BamlType`] / union shapes as BAML type text for generated function signatures.
//!
//! Shared between session-plan codegen and any other IR → BAML surface that must walk unions.

use crate::builder::baml_ir::{BamlLiteral, BamlType, BamlUnionView};

/// Render a single IR input type as BAML source text.
pub(crate) fn type_ir_to_baml(ty: &BamlType) -> String {
    match ty {
        BamlType::Primitive(tv) => tv.baml_name().to_string(),
        BamlType::Class(name) | BamlType::Enum(name) | BamlType::TypeAlias(name) => name.clone(),
        BamlType::Optional(_) | BamlType::Union(_) => match ty.union_view() {
            Some(BamlUnionView::Null) | None => "null".to_string(),
            Some(BamlUnionView::Optional(inner)) => format!("{}?", type_ir_to_baml(inner)),
            Some(BamlUnionView::OneOf(variants)) => {
                let parts: Vec<String> = variants.into_iter().map(type_ir_to_baml).collect();
                format!("({})", parts.join(" | "))
            }
            Some(BamlUnionView::OneOfOptional(variants)) => {
                let parts: Vec<String> = variants.into_iter().map(type_ir_to_baml).collect();
                format!("({})?", parts.join(" | "))
            }
        },
        BamlType::List(item) => {
            let rendered = type_ir_to_baml(item);
            if matches!(item.as_ref(), BamlType::Union(_) | BamlType::Optional(_)) {
                format!("({rendered})[]")
            } else {
                format!("{rendered}[]")
            }
        }
        BamlType::Map(k, v) => format!("map<{}, {}>", type_ir_to_baml(k), type_ir_to_baml(v)),
        BamlType::Literal(lv) => match lv {
            BamlLiteral::String(s) => format!("\"{s}\""),
            BamlLiteral::Int(i) => i.to_string(),
            BamlLiteral::Bool(b) => b.to_string(),
        },
        BamlType::Json => "json".to_string(),
        BamlType::Tuple(_) => "string".to_string(),
    }
}

/// Collect every named class/enum/alias in a union tree (including non-session-plan members).
pub(crate) fn collect_union_type_names(ty: &BamlType) -> Vec<String> {
    match ty {
        BamlType::Class(name) | BamlType::Enum(name) | BamlType::TypeAlias(name) => {
            vec![name.clone()]
        }
        BamlType::Optional(_) | BamlType::Union(_) => match ty.union_view() {
            Some(BamlUnionView::Optional(inner)) => collect_union_type_names(inner),
            Some(BamlUnionView::OneOf(variants) | BamlUnionView::OneOfOptional(variants)) => {
                variants
                    .into_iter()
                    .flat_map(collect_union_type_names)
                    .collect()
            }
            _ => vec![],
        },
        _ => vec![],
    }
}
