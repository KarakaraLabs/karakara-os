// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! Map BAML v1 IR types ([`BamlType`]) to TypeScript type expressions.
//!
//! Semantics aligned with upstream BoundaryML TS generator: primitives, optional
//! as T | null, unions, classes, enums, lists, maps. No BAML source parsing.

use std::collections::{BTreeSet, HashSet};

use genco::{lang::js, prelude::*};

use crate::builder::{
    baml_ir::{BamlIr, BamlLiteral, BamlPrimitive, BamlType, BamlUnionView},
    error::{BamlBuilderError, Result},
    tool_schema_graph::typescript::TsSymbolMap,
    ts_declarations::{TsDeclaration, TsDeclarationOrigin},
};

/// Result of mapping one IR type: TS type expression and any type names that must be declared.
#[derive(Debug, Clone)]
pub struct TsTypeFrag {
    pub expr: String,
    pub deps: Vec<String>,
}

/// Map a BAML type to a TypeScript type expression and collect referenced type names.
pub fn type_to_ts_expr(ty: &BamlType, _ir: &BamlIr) -> Result<TsTypeFrag> {
    type_to_ts_expr_with_symbols(ty, &TsSymbolMap::default())
}

/// Map a BAML type using the graph's TypeScript symbol mapping.
///
/// Dependency names stay in their original BAML spelling so IR lookup still works; only the emitted
/// expression uses the mapped TypeScript name.
pub fn type_to_ts_expr_with_symbols(ty: &BamlType, symbols: &TsSymbolMap) -> Result<TsTypeFrag> {
    let mut deps = Vec::new();
    let expr = type_to_ts_inner(ty, &mut deps, symbols)?;
    Ok(TsTypeFrag { expr, deps })
}

fn type_to_ts_inner(
    ty: &BamlType,
    deps: &mut Vec<String>,
    symbols: &TsSymbolMap,
) -> Result<String> {
    let mut recursive = |t: &BamlType| -> Result<String> { type_to_ts_inner(t, deps, symbols) };

    Ok(match ty {
        BamlType::Primitive(p) => match p {
            BamlPrimitive::String | BamlPrimitive::Media => "string".to_string(),
            BamlPrimitive::Int | BamlPrimitive::Float => "number".to_string(),
            BamlPrimitive::Bool => "boolean".to_string(),
            BamlPrimitive::Null => "null".to_string(),
        },
        BamlType::Enum(name) | BamlType::Class(name) | BamlType::TypeAlias(name) => {
            deps.push(name.clone());
            symbols.map_name(name).to_string()
        }
        BamlType::Literal(lit) => match lit {
            BamlLiteral::String(s) => format!("{:?}", s),
            BamlLiteral::Int(n) => n.to_string(),
            BamlLiteral::Bool(b) => b.to_string(),
        },
        BamlType::List(inner) => {
            let inner_ts = recursive(inner)?;
            // `A | B[]` parses as `A | (B[])` — parenthesize union element types.
            if inner_ts.contains(" | ") {
                format!("({inner_ts})[]")
            } else {
                format!("{inner_ts}[]")
            }
        }
        BamlType::Map(_k, v) => {
            let v_ts = recursive(v)?;
            format!("Record<string, {v_ts}>")
        }
        BamlType::Tuple(inner) => {
            let parts: Vec<String> = inner.iter().map(&mut recursive).collect::<Result<_>>()?;
            format!("[{}]", parts.join(", "))
        }
        BamlType::Optional(_) | BamlType::Union(_) => match ty.union_view() {
            Some(BamlUnionView::Null) | None => "null".to_string(),
            Some(BamlUnionView::Optional(inner)) => {
                let inner_ts = recursive(inner)?;
                format!("{inner_ts} | null")
            }
            Some(BamlUnionView::OneOf(variants)) => {
                let parts: Vec<String> =
                    variants.into_iter().map(recursive).collect::<Result<_>>()?;
                parts.join(" | ")
            }
            Some(BamlUnionView::OneOfOptional(variants)) => {
                let parts: Vec<String> =
                    variants.into_iter().map(recursive).collect::<Result<_>>()?;
                format!("{} | null", parts.join(" | "))
            }
        },
        BamlType::Json => "JsonValue".to_string(),
    })
}

/// Collect all type names that need declarations (classes, enums, type aliases) from a fragment's deps.
pub fn collect_type_decl_deps(frag: &TsTypeFrag) -> HashSet<String> {
    frag.deps.iter().cloned().collect()
}

/// Collect structured TypeScript declarations for the given set of type names.
///
/// Transitively closes over:
/// - **class** fields (nested classes, enums, aliases in field types)
/// - **type alias** bodies (`type A = B | C` pulls in `B`, `C`, and their fields)
///
/// so TS never references a BAML class/enum/alias name without a matching `export`. Runtime-owned
/// symbols are returned too; [`crate::builder::ts_declarations::TsDeclarationRegistry`] owns their
/// suppression.
pub fn collect_ir_type_declarations(
    ir: &BamlIr,
    needed: &HashSet<String>,
) -> Result<Vec<TsDeclaration>> {
    collect_ir_type_declarations_with_symbols(ir, needed, &TsSymbolMap::default())
}

/// Collect structured IR declarations using the graph's TypeScript symbol mapping.
pub fn collect_ir_type_declarations_with_symbols(
    ir: &BamlIr,
    needed: &HashSet<String>,
    symbols: &TsSymbolMap,
) -> Result<Vec<TsDeclaration>> {
    let mut all_needed = needed.clone();
    let mut worklist: Vec<String> = needed.iter().cloned().collect();
    while let Some(name) = worklist.pop() {
        if let Some(class_def) = ir.classes.get(&name) {
            for field in &class_def.fields {
                let frag = type_to_ts_expr_with_symbols(&field.ty, symbols)?;
                for dep in frag.deps {
                    if all_needed.insert(dep.clone()) {
                        worklist.push(dep);
                    }
                }
            }
        } else if let Some(alias_def) = ir.type_aliases.get(&name) {
            let frag = type_to_ts_expr_with_symbols(&alias_def.ty, symbols)?;
            for dep in frag.deps {
                if all_needed.insert(dep.clone()) {
                    worklist.push(dep);
                }
            }
        }
    }
    let mut names: Vec<&String> = all_needed.iter().collect();
    names.sort();
    let mut declarations = Vec::with_capacity(names.len());
    for name in names {
        if let Some(declaration) = ir_type_declaration(ir, name, symbols)? {
            declarations.push(declaration);
        }
    }
    Ok(declarations)
}

fn ir_type_declaration(
    ir: &BamlIr,
    name: &str,
    symbols: &TsSymbolMap,
) -> Result<Option<TsDeclaration>> {
    let ts_symbol = symbols.map_name(name);
    if let Some(class_def) = ir.classes.get(name) {
        let mut fields: js::Tokens = quote!();
        let mut dependencies = BTreeSet::new();
        for field in &class_def.fields {
            let frag = type_to_ts_expr_with_symbols(&field.ty, symbols)?;
            dependencies.extend(
                frag.deps
                    .iter()
                    .map(|dep| symbols.map_name(dep).to_string()),
            );
            let fname = field.name.as_str();
            let type_expr = frag.expr.as_str();
            quote_in!(fields => $(fname): $(type_expr););
            fields.push();
        }
        let mut tokens: js::Tokens = quote!();
        quote_in!(tokens => export interface $(ts_symbol) { $(fields) });
        Ok(Some(TsDeclaration {
            symbol: ts_symbol.to_string(),
            body: render_tokens(tokens)?,
            dependencies,
            origin: TsDeclarationOrigin::BamlIr,
        }))
    } else if let Some(enum_def) = ir.enums.get(name) {
        let variants: Vec<String> = enum_def
            .values
            .iter()
            .map(|v| {
                let escaped = v.replace('\\', "\\\\").replace('\"', "\\\"");
                format!("\"{escaped}\"")
            })
            .collect();
        let union_expr = variants.join(" | ");
        Ok(Some(TsDeclaration {
            symbol: ts_symbol.to_string(),
            body: format!("export type {ts_symbol} = {union_expr};"),
            dependencies: BTreeSet::new(),
            origin: TsDeclarationOrigin::BamlIr,
        }))
    } else if let Some(alias_def) = ir.type_aliases.get(name) {
        let (type_expr, dependencies) = if name == "OpaqueJson" {
            ("JsonValue".to_string(), BTreeSet::new())
        } else {
            let frag = type_to_ts_expr_with_symbols(&alias_def.ty, symbols)?;
            (
                frag.expr,
                frag.deps
                    .iter()
                    .map(|dep| symbols.map_name(dep).to_string())
                    .collect(),
            )
        };
        Ok(Some(TsDeclaration {
            symbol: ts_symbol.to_string(),
            body: format!("export type {ts_symbol} = {type_expr};"),
            dependencies,
            origin: TsDeclarationOrigin::BamlIr,
        }))
    } else {
        Ok(None)
    }
}

fn render_tokens(tokens: js::Tokens) -> Result<String> {
    tokens
        .to_file_string()
        .map(|rendered| rendered.trim_end().to_string())
        .map_err(|error| {
            BamlBuilderError::InvalidArgument(format!("TypeScript render error: {error}"))
        })
}

/// Emit TypeScript type declarations (interfaces, enums, type aliases) for the given set of type names.
///
/// Compatibility renderer for callers that still want one token stream. Symbols owned by the static
/// runtime block are skipped because [`render_runtime_typescript`](baml_rt_tools::ts_gen::render_runtime_typescript)
/// emits them.
pub fn emit_type_declarations_tokens(ir: &BamlIr, needed: &HashSet<String>) -> Result<js::Tokens> {
    let declarations = collect_ir_type_declarations(ir, needed)?;
    let runtime_symbols: HashSet<&str> = baml_rt_tools::ts_gen::runtime_typescript_symbols()
        .iter()
        .copied()
        .collect();

    let mut out: js::Tokens = quote!();
    for declaration in declarations {
        if runtime_symbols.contains(declaration.symbol.as_str()) {
            continue;
        }
        for line in declaration.body.lines() {
            quote_in!(out => $(line));
            out.push();
        }
        out.line();
    }
    Ok(out)
}
