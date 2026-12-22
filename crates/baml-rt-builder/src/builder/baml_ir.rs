// SPDX-FileCopyrightText: 2026 Karakara Labs
//
// SPDX-License-Identifier: Apache-2.0

//! BAML v1 intermediate representation for builder codegen and analysis.
//!
//! Compiles and type-checks a `baml_src/` directory through `baml_db` and extracts
//! workspace classes, enums, type aliases, and LLM functions from `baml_compiler2_hir`
//! without running full bytecode emission.

use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use baml_base::{Literal, SourceFile, SourceRootKind};
use baml_compiler2_hir::{
    file_package::file_package,
    item_data::{
        class_data, enum_data, file_classes, file_enums, file_functions, file_type_aliases,
        function_data, function_llm_meta, function_source_map, llm_prompt_spans, method_owner,
        type_alias_data,
    },
    type_ref::{TypeRefId, TypeRefKind, TypeRefStore},
};
use baml_db::{CheckedWorld, ProjectDatabase, ProjectDiagnostics, SourceRootSpec};

use crate::builder::error::{BamlBuilderError, Result};

/// Primitive scalar type in the builder IR.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BamlPrimitive {
    String,
    Int,
    Float,
    Bool,
    Null,
    Media,
}

impl BamlPrimitive {
    pub fn baml_name(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Int => "int",
            Self::Float => "float",
            Self::Bool => "bool",
            Self::Null => "null",
            Self::Media => "image",
        }
    }
}

/// Literal scalar type in the builder IR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BamlLiteral {
    String(String),
    Int(i64),
    Bool(bool),
}

/// Normalized BAML type expression used by TS codegen, return-shape analysis, catalog rendering,
/// and generated session-phase signatures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BamlType {
    Primitive(BamlPrimitive),
    Class(String),
    Enum(String),
    TypeAlias(String),
    Literal(BamlLiteral),
    List(Box<BamlType>),
    Map(Box<BamlType>, Box<BamlType>),
    Optional(Box<BamlType>),
    Union(Vec<BamlType>),
    Tuple(Vec<BamlType>),
    /// Arbitrary JSON (`json` / `unknown` / `Uint8Array`).
    Json,
}

/// Normalized view of a union or optional type, matching the nullable/one-of decomposition
/// expected by TS codegen, catalog rendering, and return-shape analysis.
#[derive(Debug)]
pub enum BamlUnionView<'a> {
    Null,
    Optional(&'a BamlType),
    OneOf(Vec<&'a BamlType>),
    OneOfOptional(Vec<&'a BamlType>),
}

impl BamlType {
    /// Decompose an `Optional` or `Union` type into its non-null members and nullability.
    pub fn union_view(&self) -> Option<BamlUnionView<'_>> {
        match self {
            Self::Optional(inner) => {
                let mut members = Vec::new();
                let mut has_null = true;
                collect_union_members(inner, &mut members, &mut has_null);
                Some(classify_union(members, has_null))
            }
            Self::Union(variants) => {
                let mut members = Vec::new();
                let mut has_null = false;
                for v in variants {
                    collect_union_members(v, &mut members, &mut has_null);
                }
                Some(classify_union(members, has_null))
            }
            _ => None,
        }
    }
}

fn collect_union_members<'a>(ty: &'a BamlType, out: &mut Vec<&'a BamlType>, has_null: &mut bool) {
    match ty {
        BamlType::Primitive(BamlPrimitive::Null) => *has_null = true,
        BamlType::Optional(inner) => {
            *has_null = true;
            collect_union_members(inner, out, has_null);
        }
        BamlType::Union(variants) => {
            for v in variants {
                collect_union_members(v, out, has_null);
            }
        }
        other => out.push(other),
    }
}

fn classify_union<'a>(members: Vec<&'a BamlType>, has_null: bool) -> BamlUnionView<'a> {
    if members.is_empty() {
        BamlUnionView::Null
    } else if members.len() == 1 && has_null {
        BamlUnionView::Optional(members[0])
    } else if has_null {
        BamlUnionView::OneOfOptional(members)
    } else {
        BamlUnionView::OneOf(members)
    }
}

#[derive(Debug, Clone)]
pub struct BamlField {
    pub name: String,
    pub alias: Option<String>,
    pub ty: BamlType,
    pub description: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BamlClass {
    pub name: String,
    pub fields: Vec<BamlField>,
}

#[derive(Debug, Clone)]
pub struct BamlEnum {
    pub name: String,
    pub values: Vec<String>,
    pub variant_aliases: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct BamlTypeAlias {
    pub name: String,
    pub ty: BamlType,
}

#[derive(Debug, Clone)]
pub struct BamlFunction {
    pub name: String,
    pub inputs: Vec<(String, BamlType)>,
    pub output: BamlType,
    /// Expression written after `client:` in the function body (e.g. `OpenRouterGPT()`).
    pub client_expr: String,
    /// Inner body of the `prompt:` backtick template (delimiters stripped).
    pub prompt_template: String,
}

/// Type-checked BAML v1 program IR for a workspace `baml_src/` directory.
#[derive(Debug, Clone, Default)]
pub struct BamlIr {
    pub classes: BTreeMap<String, BamlClass>,
    pub enums: BTreeMap<String, BamlEnum>,
    pub type_aliases: BTreeMap<String, BamlTypeAlias>,
    pub functions: BTreeMap<String, BamlFunction>,
}

struct KnownSymbols {
    classes: HashSet<String>,
    enums: HashSet<String>,
    type_aliases: HashSet<String>,
}

impl BamlIr {
    /// Load, parse, and type-check every `.baml` file under `baml_src_dir`.
    pub fn from_directory(baml_src_dir: &Path) -> Result<Self> {
        let mut files = BTreeMap::new();
        collect_baml_files(baml_src_dir, &mut files)?;
        Self::from_files(baml_src_dir, &files)
    }

    /// Load, parse, and type-check in-memory `.baml` sources.
    pub fn from_files(root: &Path, files: &BTreeMap<PathBuf, String>) -> Result<Self> {
        let mut db = ProjectDatabase::new();
        db.ensure_stdlib_sources();
        let source_root = db
            .add_source_root(SourceRootSpec::new(root, SourceRootKind::Workspace))
            .map_err(|e| BamlBuilderError::RuntimeLoadFailed { source: e.into() })?;
        db.add_or_update_files_in(
            source_root,
            files
                .iter()
                .map(|(path, source)| (path.as_path(), source.as_str())),
        )
        .map_err(|e| BamlBuilderError::RuntimeLoadFailed { source: e.into() })?;

        let diagnostics = ProjectDiagnostics::collect(&db);
        if let Err(refused) = CheckedWorld::check(&diagnostics, source_root) {
            let all = baml_compiler2_hir::compiler2_all_files(&db);
            let sources = all
                .iter()
                .map(|file| (file.file_id(&db), file.text(&db).clone()))
                .collect();
            let paths = all
                .iter()
                .map(|file| (file.file_id(&db), db.file_location(*file).to_path_buf()))
                .collect();
            let rendered = baml_compiler_diagnostics::render::render_diagnostics(
                refused.errors(),
                &sources,
                &paths,
                &baml_compiler_diagnostics::render::RenderConfig::agent(),
            );
            return Err(BamlBuilderError::RuntimeLoadFailed {
                source: anyhow::Error::msg(rendered),
            });
        }

        let mut workspace_files: Vec<SourceFile> = source_root.files(&db).to_vec();
        workspace_files.sort_by_key(|f| f.path(&db).to_string());

        let known = collect_known_symbols(&db, &workspace_files);

        let mut ir = BamlIr::default();

        for &file in &workspace_files {
            let ns_prefix = namespace_prefix(&db, file);

            for &class_loc in file_classes(&db, file) {
                let data = class_data(&db, class_loc);
                let name = qualify_name(&ns_prefix, data.name.as_str());
                let fields = data
                    .fields
                    .iter()
                    .map(|field| BamlField {
                        name: field.name.to_string(),
                        alias: field.attrs.schema.alias.clone(),
                        ty: lower_type_ref(&data.type_refs, field.type_ref, &ns_prefix, &known),
                        description: field.attrs.schema.description.clone(),
                    })
                    .collect();
                ir.classes.insert(name.clone(), BamlClass { name, fields });
            }

            for &enum_loc in file_enums(&db, file) {
                let data = enum_data(&db, enum_loc);
                let name = qualify_name(&ns_prefix, data.name.as_str());
                let values = data.variants.iter().map(|v| v.name.to_string()).collect();
                let variant_aliases = data
                    .variants
                    .iter()
                    .filter_map(|v| {
                        v.attrs
                            .schema
                            .alias
                            .as_ref()
                            .map(|alias| (v.name.to_string(), alias.clone()))
                    })
                    .collect();
                ir.enums.insert(
                    name.clone(),
                    BamlEnum {
                        name,
                        values,
                        variant_aliases,
                    },
                );
            }

            for &alias_loc in file_type_aliases(&db, file) {
                let data = type_alias_data(&db, alias_loc);
                let Some(value_id) = data.value else {
                    continue;
                };
                let name = qualify_name(&ns_prefix, data.name.as_str());
                let ty = lower_type_ref(&data.type_refs, value_id, &ns_prefix, &known);
                ir.type_aliases
                    .insert(name.clone(), BamlTypeAlias { name, ty });
            }

            let source_text = file.text(&db);
            for &func_loc in file_functions(&db, file) {
                if method_owner(&db, func_loc).is_some() {
                    continue;
                }
                let data = function_data(&db, func_loc);
                if data.name.as_str().contains('@') {
                    continue;
                }
                if function_llm_meta(&db, func_loc).is_none() {
                    continue;
                }

                let name = qualify_name(&ns_prefix, data.name.as_str());
                let inputs: Vec<(String, BamlType)> = data
                    .params
                    .iter()
                    .filter(|p| {
                        // BAML v1 appends synthetic `client: ai.Client? = null` and
                        // `on_event: ((ai.events.Event) -> void)? = null` parameters to every
                        // declarative LLM function during CST lowering.
                        !(p.has_default && matches!(p.name.as_str(), "client" | "on_event"))
                    })
                    .map(|p| {
                        let ty = p
                            .type_ref
                            .map(|id| lower_type_ref(&data.type_refs, id, &ns_prefix, &known))
                            .unwrap_or(BamlType::Json);
                        (p.name.to_string(), ty)
                    })
                    .collect();

                let output = data
                    .return_type
                    .map(|id| lower_type_ref(&data.type_refs, id, &ns_prefix, &known))
                    .unwrap_or(BamlType::Primitive(BamlPrimitive::Null));

                let prompt_spans = llm_prompt_spans(&db, func_loc);
                let prompt_template = prompt_spans
                    .as_ref()
                    .map(|spans| {
                        let start: usize = spans.literal.start().into();
                        let end: usize = spans.literal.end().into();
                        strip_prompt_delimiters(&source_text[start..end]).to_string()
                    })
                    .unwrap_or_default();

                let func_span = function_source_map(&db, func_loc).span;
                let func_start: usize = func_span.start().into();
                let func_end: usize = func_span.end().into();
                let prompt_rel_range = prompt_spans.as_ref().map(|spans| {
                    let s: usize = spans.literal.start().into();
                    let e: usize = spans.literal.end().into();
                    (s.saturating_sub(func_start), e.saturating_sub(func_start))
                });
                let client_expr =
                    extract_client_expr(&source_text[func_start..func_end], prompt_rel_range)
                        .unwrap_or_default();

                ir.functions.insert(
                    name.clone(),
                    BamlFunction {
                        name,
                        inputs,
                        output,
                        client_expr,
                        prompt_template,
                    },
                );
            }
        }

        Ok(ir)
    }
}

fn collect_baml_files(dir: &Path, files: &mut BTreeMap<PathBuf, String>) -> Result<()> {
    if !dir.is_dir() {
        return Err(BamlBuilderError::BamlSrcNotFound {
            path: dir.to_path_buf(),
        });
    }
    for entry in fs::read_dir(dir).map_err(BamlBuilderError::Io)? {
        let path = entry.map_err(BamlBuilderError::Io)?.path();
        if path.is_dir() {
            collect_baml_files(&path, files)?;
        } else if path.extension().is_some_and(|ext| ext == "baml") {
            let source = fs::read_to_string(&path).map_err(BamlBuilderError::Io)?;
            files.insert(path, source);
        }
    }
    Ok(())
}

fn namespace_prefix(db: &ProjectDatabase, file: SourceFile) -> String {
    let pkg = file_package(db, file);
    if pkg.namespace_path.is_empty() {
        String::new()
    } else {
        pkg.namespace_path
            .iter()
            .map(baml_base::Name::as_str)
            .collect::<Vec<_>>()
            .join(".")
    }
}

fn qualify_name(ns_prefix: &str, name: &str) -> String {
    if ns_prefix.is_empty() {
        name.to_string()
    } else {
        format!("{ns_prefix}.{name}")
    }
}

fn collect_known_symbols(db: &ProjectDatabase, files: &[SourceFile]) -> KnownSymbols {
    let mut known = KnownSymbols {
        classes: HashSet::new(),
        enums: HashSet::new(),
        type_aliases: HashSet::new(),
    };
    for &file in files {
        let ns_prefix = namespace_prefix(db, file);
        for &loc in file_classes(db, file) {
            known
                .classes
                .insert(qualify_name(&ns_prefix, class_data(db, loc).name.as_str()));
        }
        for &loc in file_enums(db, file) {
            known
                .enums
                .insert(qualify_name(&ns_prefix, enum_data(db, loc).name.as_str()));
        }
        for &loc in file_type_aliases(db, file) {
            known.type_aliases.insert(qualify_name(
                &ns_prefix,
                type_alias_data(db, loc).name.as_str(),
            ));
        }
    }
    known
}

fn lower_type_ref(
    store: &TypeRefStore,
    id: TypeRefId,
    ns_prefix: &str,
    known: &KnownSymbols,
) -> BamlType {
    match &store.get(id).kind {
        TypeRefKind::String => BamlType::Primitive(BamlPrimitive::String),
        TypeRefKind::Int | TypeRefKind::Bigint => BamlType::Primitive(BamlPrimitive::Int),
        TypeRefKind::Float => BamlType::Primitive(BamlPrimitive::Float),
        TypeRefKind::Bool => BamlType::Primitive(BamlPrimitive::Bool),
        TypeRefKind::Null => BamlType::Primitive(BamlPrimitive::Null),
        TypeRefKind::Optional { inner } => {
            BamlType::Optional(Box::new(lower_type_ref(store, *inner, ns_prefix, known)))
        }
        TypeRefKind::List { inner } => {
            BamlType::List(Box::new(lower_type_ref(store, *inner, ns_prefix, known)))
        }
        TypeRefKind::Map { key, value } => BamlType::Map(
            Box::new(lower_type_ref(store, *key, ns_prefix, known)),
            Box::new(lower_type_ref(store, *value, ns_prefix, known)),
        ),
        TypeRefKind::Union { variants } => BamlType::Union(
            variants
                .iter()
                .map(|v| lower_type_ref(store, *v, ns_prefix, known))
                .collect(),
        ),
        TypeRefKind::Tuple { elements } => BamlType::Tuple(
            elements
                .iter()
                .map(|e| lower_type_ref(store, *e, ns_prefix, known))
                .collect(),
        ),
        TypeRefKind::Literal { value } => match value {
            Literal::String(s) => BamlType::Literal(BamlLiteral::String(s.clone())),
            Literal::Int(i) => BamlType::Literal(BamlLiteral::Int(*i)),
            Literal::Bool(b) => BamlType::Literal(BamlLiteral::Bool(*b)),
            Literal::Float(_) | Literal::Bigint(_) => BamlType::Primitive(BamlPrimitive::Float),
        },
        TypeRefKind::Path { path, .. } => {
            let raw = path
                .iter()
                .map(baml_base::Name::as_str)
                .collect::<Vec<_>>()
                .join(".");
            resolve_named_type(&raw, ns_prefix, known)
        }
        TypeRefKind::Uint8Array
        | TypeRefKind::Unknown
        | TypeRefKind::Never
        | TypeRefKind::Type
        | TypeRefKind::Error
        | TypeRefKind::Missing
        | TypeRefKind::Infer
        | TypeRefKind::Function { .. }
        | TypeRefKind::AssociatedTypeProjection { .. } => BamlType::Json,
    }
}

fn resolve_named_type(raw: &str, ns_prefix: &str, known: &KnownSymbols) -> BamlType {
    if raw == "json" || raw == "baml.json" {
        return BamlType::Json;
    }
    if matches!(
        raw,
        "image"
            | "audio"
            | "pdf"
            | "video"
            | "baml.media.Image"
            | "baml.media.Audio"
            | "baml.media.Pdf"
            | "baml.media.Video"
    ) {
        return BamlType::Primitive(BamlPrimitive::Media);
    }

    let qualified = if !ns_prefix.is_empty() && !raw.contains('.') {
        Some(format!("{ns_prefix}.{raw}"))
    } else {
        None
    };

    for candidate in qualified
        .iter()
        .map(String::as_str)
        .chain(std::iter::once(raw))
    {
        if known.classes.contains(candidate) {
            return BamlType::Class(candidate.to_string());
        }
        if known.enums.contains(candidate) {
            return BamlType::Enum(candidate.to_string());
        }
        if known.type_aliases.contains(candidate) {
            return BamlType::TypeAlias(candidate.to_string());
        }
    }

    BamlType::Class(raw.to_string())
}

fn strip_prompt_delimiters(raw: &str) -> &str {
    if let Some(inner) = raw.strip_prefix('`').and_then(|s| s.strip_suffix('`')) {
        return inner;
    }
    if let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        return inner;
    }
    raw
}

/// Extract the `client: <expr>` expression from an LLM function's source text.
///
/// Skips comments, string literals, and the function's prompt literal span, then reads
/// balanced expressions (including multi-line constructors like `openai.OpenRouterClient.new(...)`).
fn extract_client_expr(func_source: &str, prompt_range: Option<(usize, usize)>) -> Option<String> {
    let bytes = func_source.as_bytes();
    // Skip past the signature to the opening `{` of the body.
    let mut i = 0;
    let mut paren_depth = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => paren_depth += 1,
            b')' => paren_depth = paren_depth.saturating_sub(1),
            b'{' if paren_depth == 0 => {
                i += 1;
                break;
            }
            _ => {}
        }
        i += 1;
    }

    let body_end = func_source.rfind('}')?;
    let mut brace_depth = 0usize;

    while i < body_end {
        if let Some((ps, pe)) = prompt_range
            && i >= ps
            && i < pe
        {
            i = pe;
            continue;
        }
        if let Some(next) = skip_comment_or_string(bytes, i) {
            i = next;
            continue;
        }
        match bytes[i] {
            b'{' | b'(' | b'[' => {
                brace_depth += 1;
                i += 1;
                continue;
            }
            b'}' | b')' | b']' => {
                brace_depth = brace_depth.saturating_sub(1);
                i += 1;
                continue;
            }
            _ => {}
        }

        if brace_depth == 0 && is_word_at(bytes, i, b"client") {
            let mut p = i + b"client".len();
            while p < body_end && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            if p < body_end && bytes[p] == b':' {
                p += 1;
                while p < body_end && bytes[p].is_ascii_whitespace() {
                    p += 1;
                }
                let expr_start = p;
                let mut depth = 0usize;
                while p < body_end {
                    if let Some((ps, pe)) = prompt_range
                        && p >= ps
                        && p < pe
                    {
                        break;
                    }
                    if let Some(next) = skip_comment_or_string(bytes, p) {
                        p = next;
                        continue;
                    }
                    match bytes[p] {
                        b'(' | b'{' | b'[' => {
                            depth += 1;
                            p += 1;
                        }
                        b')' | b'}' | b']' => {
                            if depth == 0 {
                                break;
                            }
                            depth -= 1;
                            p += 1;
                        }
                        b';' | b',' if depth == 0 => break,
                        b'\n' if depth == 0 => {
                            let mut look = p + 1;
                            while look < body_end && matches!(bytes[look], b' ' | b'\t' | b'\r') {
                                look += 1;
                            }
                            if look >= body_end
                                || bytes[look] == b'}'
                                || is_declarative_field_start(bytes, look, body_end)
                            {
                                break;
                            }
                            p += 1;
                        }
                        _ => p += 1,
                    }
                }
                let expr = func_source[expr_start..p].trim();
                if !expr.is_empty() {
                    return Some(expr.to_string());
                }
            }
        }
        i += 1;
    }

    None
}

fn is_declarative_field_start(bytes: &[u8], start: usize, end: usize) -> bool {
    let mut p = start;
    while p < end && (bytes[p].is_ascii_alphanumeric() || bytes[p] == b'_') {
        p += 1;
    }
    if p == start {
        return false;
    }
    while p < end && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    p < end && bytes[p] == b':'
}

fn is_word_at(bytes: &[u8], i: usize, word: &[u8]) -> bool {
    if i + word.len() > bytes.len() || &bytes[i..i + word.len()] != word {
        return false;
    }
    if i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_') {
        return false;
    }
    let after = i + word.len();
    after == bytes.len() || !(bytes[after].is_ascii_alphanumeric() || bytes[after] == b'_')
}

fn skip_comment_or_string(bytes: &[u8], i: usize) -> Option<usize> {
    if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
        let mut j = i + 2;
        while j < bytes.len() && bytes[j] != b'\n' {
            j += 1;
        }
        return Some(j);
    }
    if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
        let mut j = i + 2;
        while j + 1 < bytes.len() && !(bytes[j] == b'*' && bytes[j + 1] == b'/') {
            j += 1;
        }
        return Some((j + 2).min(bytes.len()));
    }
    if bytes[i] == b'"' {
        let mut j = i + 1;
        while j < bytes.len() && bytes[j] != b'"' {
            if bytes[j] == b'\\' && j + 1 < bytes.len() {
                j += 2;
                continue;
            }
            j += 1;
        }
        return Some((j + 1).min(bytes.len()));
    }
    if bytes[i] == b'`' {
        let mut j = i + 1;
        while j < bytes.len() && bytes[j] != b'`' {
            if bytes[j] == b'\\' && j + 1 < bytes.len() {
                j += 2;
                continue;
            }
            j += 1;
        }
        return Some((j + 1).min(bytes.len()));
    }
    None
}
