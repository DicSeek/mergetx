//! Byte-anchored Rust analysis. All uncertain dependencies remain approximate.
use mergetx_core::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
};
use tree_sitter::{Node, Parser};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub record: SymbolRecord,
    pub body: Option<Scope>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Scope {
    pub span: ByteSpan,
    pub entries: Vec<Entry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Analysis {
    pub schema_version: u32,
    pub file_path: String,
    pub source_hash: [u8; 32],
    pub scope: Scope,
    pub symbols: Vec<SymbolRecord>,
    pub references: Vec<Reference>,
    pub opaque_reasons: Vec<String>,
    pub syntax_valid: bool,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
}

/// Bounded, process-local reuse of complete file analyses. Identity includes
/// both the normalized repository path and every source byte, so branch order,
/// timestamps and edits of the same length cannot produce a stale analysis.
/// This is changed-file incremental analysis, not incremental Tree-sitter edits.
pub struct AnalysisCache {
    capacity: usize,
    entries: BTreeMap<(String, [u8; 32]), Arc<Analysis>>,
    insertion_order: VecDeque<(String, [u8; 32])>,
    stats: CacheStats,
}

impl Default for AnalysisCache {
    fn default() -> Self {
        Self::new(1024)
    }
}

impl AnalysisCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            entries: BTreeMap::new(),
            insertion_order: VecDeque::new(),
            stats: CacheStats::default(),
        }
    }

    pub fn stats(&self) -> CacheStats {
        self.stats
    }

    pub fn analyze(&mut self, path: &str, source: &str) -> Result<Arc<Analysis>, String> {
        let path = validate_repo_path(path)?;
        let key = (path.clone(), hash_bytes(source));
        if let Some(analysis) = self.entries.get(&key) {
            self.stats.hits += 1;
            return Ok(Arc::clone(analysis));
        }
        self.stats.misses += 1;
        let analysis = Arc::new(analyze(&path, source)?);
        if self.capacity > 0 {
            if self.entries.len() == self.capacity
                && let Some(oldest) = self.insertion_order.pop_front()
            {
                self.entries.remove(&oldest);
                self.stats.evictions += 1;
            }
            self.insertion_order.push_back(key.clone());
            self.entries.insert(key, Arc::clone(&analysis));
        }
        Ok(analysis)
    }
}

pub fn analyze(path: &str, source: &str) -> Result<Analysis, String> {
    let path = validate_repo_path(path)?;
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .map_err(|e| e.to_string())?;
    let tree = parser
        .parse(source, None)
        .ok_or("parser returned no tree")?;
    let root = tree.root_node();
    let mut reasons = BTreeSet::new();
    if !path.ends_with(".rs") {
        reasons.insert("non_rust_file".into());
    }
    if root.has_error() {
        reasons.insert("syntax_error_or_missing_node".into());
    }
    if contains_kind(root, &["abstract_type"]) {
        reasons.insert("opaque_impl_trait_interface".into());
    }
    check_attributes(root, source, &mut reasons);
    let scope = extract_scope(
        root,
        ByteSpan {
            start: 0,
            end: source.len(),
        },
        &path,
        &[],
        source,
        &mut reasons,
    );
    let mut symbols = Vec::new();
    flatten(&scope, &mut symbols);
    let references = extract_references(root, source, &symbols);
    Ok(Analysis {
        schema_version: SCHEMA_VERSION,
        file_path: path,
        source_hash: hash_bytes(source),
        scope,
        symbols,
        references,
        opaque_reasons: reasons.into_iter().collect(),
        syntax_valid: !root.has_error(),
    })
}

fn flatten(scope: &Scope, records: &mut Vec<SymbolRecord>) {
    for entry in &scope.entries {
        records.push(entry.record.clone());
        if let Some(body) = &entry.body {
            flatten(body, records);
        }
    }
}

fn text<'a>(node: Node<'_>, source: &'a str) -> &'a str {
    &source[node.byte_range()]
}

/// Token hashes preserve literal contents (including whitespace inside strings).
fn token_bytes(node: Node<'_>, source: &str, output: &mut Vec<u8>) {
    if matches!(node.kind(), "line_comment" | "block_comment") {
        return;
    }
    if node.child_count() == 0 {
        output.extend_from_slice(text(node, source).as_bytes());
        output.push(0);
    } else {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            token_bytes(child, source, output);
        }
    }
}

fn fingerprint(node: Node<'_>, source: &str) -> [u8; 32] {
    let mut bytes = Vec::new();
    token_bytes(node, source, &mut bytes);
    hash_bytes(bytes)
}

fn signature(node: Node<'_>, source: &str) -> [u8; 32] {
    // Functions and impl/mod containers exclude implementation bodies. Struct,
    // enum and trait interfaces include their complete declaration lists.
    if matches!(node.kind(), "function_item" | "impl_item" | "mod_item") {
        let mut bytes = Vec::new();
        let body = node.child_by_field_name("body");
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if Some(child) != body {
                token_bytes(child, source, &mut bytes);
            }
        }
        hash_bytes(bytes)
    } else {
        fingerprint(node, source)
    }
}

fn contains_kind(node: Node<'_>, kinds: &[&str]) -> bool {
    if kinds.contains(&node.kind()) {
        return true;
    }
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .any(|child| contains_kind(child, kinds))
}

fn extract_scope(
    node: Node<'_>,
    span: ByteSpan,
    path: &str,
    containers: &[String],
    source: &str,
    reasons: &mut BTreeSet<String>,
) -> Scope {
    let mut entries = Vec::new();
    let mut pending: Vec<Node<'_>> = Vec::new();
    let mut cursor = node.walk();
    let mut seen = BTreeSet::new();
    for child in node.named_children(&mut cursor) {
        if matches!(
            child.kind(),
            "line_comment" | "block_comment" | "attribute_item"
        ) {
            pending.push(child);
            continue;
        }
        if child.kind() == "inner_attribute_item" {
            pending.clear();
            continue;
        }
        let kind = match child.kind() {
            "function_item" => {
                if containers.last().is_some_and(|s| s.starts_with("impl:")) {
                    SymbolKind::Method
                } else {
                    SymbolKind::Fn
                }
            }
            "struct_item" => SymbolKind::Struct,
            "enum_item" => SymbolKind::Enum,
            "trait_item" => SymbolKind::Trait,
            "impl_item" => SymbolKind::Impl,
            "type_item" | "associated_type" => SymbolKind::TypeAlias,
            "const_item" => SymbolKind::Const,
            "static_item" => SymbolKind::Static,
            "mod_item" => SymbolKind::ModDecl,
            "use_declaration" => SymbolKind::UseGroup,
            "macro_definition" => {
                reasons.insert("macro_definition".into());
                SymbolKind::MacroDef
            }
            _ => {
                reasons.insert(format!("unsupported_syntax:{}", child.kind()));
                pending.clear();
                continue;
            }
        };
        let body = if matches!(kind, SymbolKind::Impl | SymbolKind::ModDecl) {
            child.child_by_field_name("body")
        } else {
            None
        };
        let name = if kind == SymbolKind::Impl {
            source[child.start_byte()..body.map_or(child.end_byte(), |b| b.start_byte())]
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        } else if kind == SymbolKind::UseGroup {
            child
                .child_by_field_name("argument")
                .map(|arg| text(arg, source).to_owned())
                .unwrap_or_default()
        } else {
            child
                .child_by_field_name("name")
                .map(|n| text(n, source).to_owned())
                .unwrap_or_default()
        };
        let name = if kind == SymbolKind::UseGroup {
            name.chars().filter(|c| !c.is_whitespace()).collect()
        } else {
            name
        };
        let mut start = child.start_byte();
        for trivia in pending.iter().rev() {
            let gap = &source[trivia.end_byte()..start];
            let attached_attribute = trivia.kind() == "attribute_item";
            let prologue = text(*trivia, source).starts_with("//!")
                || text(*trivia, source).starts_with("/*!");
            if prologue
                || (!attached_attribute
                    && (gap.matches('\n').count() > 1 || !gap.trim().is_empty()))
            {
                break;
            }
            start = trivia.start_byte();
        }
        let leading = &source[start..child.start_byte()];
        let attr_cfg = pending.iter().any(|p| {
            p.kind() == "attribute_item"
                && (text(*p, source).contains("cfg") || !known_attribute(text(*p, source)))
        });
        if attr_cfg {
            reasons.insert("conditional_or_procedural_attribute".into());
        }
        if kind == SymbolKind::UseGroup
            && (name.contains('*') || name.contains('{') || !leading.trim().is_empty())
        {
            reasons.insert("complex_or_attributed_use".into());
        }
        if contains_kind(child, &["macro_invocation"]) {
            reasons.insert("macro_invocation".into());
        }
        let line_start = source[..start].rfind('\n').map_or(0, |i| i + 1);
        if line_start >= span.start && source[line_start..start].trim().is_empty() {
            start = line_start;
        }
        let disambiguator = if kind == SymbolKind::Impl {
            Some(
                hash_bytes(
                    &source.as_bytes()
                        [child.start_byte()..body.map_or(child.end_byte(), |b| b.start_byte())],
                )[..6]
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect(),
            )
        } else {
            None
        };
        let key = SymbolKey {
            file_path: path.into(),
            language: LanguageId::Rust,
            container_path: containers.to_vec(),
            kind: kind.clone(),
            name: name.clone(),
            disambiguator,
        };
        if !seen.insert(key.clone()) {
            reasons.insert(format!("ambiguous_or_duplicate_symbol:{key}"));
        }
        if matches!(kind, SymbolKind::MacroDef) {
            reasons.insert("macro_definition".into());
        }
        let visibility = {
            let mut walk = child.walk();
            let vis = child
                .named_children(&mut walk)
                .find(|n| n.kind() == "visibility_modifier");
            match vis.map(|v| text(v, source)) {
                Some("pub") => Visibility::Public,
                Some("pub(crate)") => Visibility::PubCrate,
                Some(v) => Visibility::Restricted(v.into()),
                None => Visibility::Private,
            }
        };
        let nested = body.map(|body| {
            let mut nested_containers = containers.to_vec();
            nested_containers.push(format!(
                "{}:{name}",
                if kind == SymbolKind::Impl {
                    "impl"
                } else {
                    "mod"
                }
            ));
            extract_scope(
                body,
                ByteSpan {
                    start: body.start_byte() + 1,
                    end: body.end_byte() - 1,
                },
                path,
                &nested_containers,
                source,
                reasons,
            )
        });
        let mut signature_bytes = signature(child, source).to_vec();
        for attr in pending.iter().filter(|p| p.kind() == "attribute_item") {
            token_bytes(*attr, source, &mut signature_bytes);
        }
        let mut nested_attribute_reasons = BTreeSet::new();
        check_attributes(child, source, &mut nested_attribute_reasons);
        entries.push(Entry {
            record: SymbolRecord {
                key,
                owned_span: ByteSpan {
                    start,
                    end: child.end_byte(),
                },
                decl_span: ByteSpan {
                    start: child.start_byte(),
                    end: child.end_byte(),
                },
                visibility,
                signature_hash: hash_bytes(signature_bytes),
                body_hash: hash_bytes(&source.as_bytes()[start..child.end_byte()]),
                has_opaque_syntax: attr_cfg
                    || !nested_attribute_reasons.is_empty()
                    || contains_kind(
                        child,
                        &[
                            "macro_invocation",
                            "macro_definition",
                            "ERROR",
                            "abstract_type",
                        ],
                    ),
            },
            body: nested,
        });
        pending.clear();
    }
    Scope { span, entries }
}

fn known_attribute(attr: &str) -> bool {
    if let Some(derive) = attr.trim().strip_prefix("#[derive(") {
        let derive = derive.trim_end_matches(")]");
        if derive.split(',').any(|name| {
            !matches!(
                name.trim(),
                "Debug"
                    | "Clone"
                    | "Copy"
                    | "PartialEq"
                    | "Eq"
                    | "PartialOrd"
                    | "Ord"
                    | "Hash"
                    | "Default"
            )
        }) {
            return false;
        }
    }
    let head = attr
        .trim_start_matches("#[")
        .split(['(', ']', '='])
        .next()
        .unwrap_or("")
        .trim();
    matches!(
        head,
        "derive"
            | "test"
            | "ignore"
            | "should_panic"
            | "inline"
            | "cold"
            | "must_use"
            | "allow"
            | "warn"
            | "deny"
            | "forbid"
            | "doc"
            | "repr"
            | "deprecated"
            | "non_exhaustive"
            | "no_mangle"
            | "export_name"
            | "link"
            | "link_name"
    )
}

fn check_attributes(node: Node<'_>, source: &str, reasons: &mut BTreeSet<String>) {
    if matches!(node.kind(), "attribute_item" | "inner_attribute_item") {
        let attr = text(node, source).replace("#![", "#[");
        if !known_attribute(&attr) || attr.contains("cfg") {
            reasons.insert("conditional_or_procedural_attribute".into());
            if node.kind() == "inner_attribute_item" {
                reasons.insert("opaque_file_attribute".into());
            }
        }
        if attr.starts_with("#[derive(") {
            let derives = attr.trim_start_matches("#[derive(").trim_end_matches(")]");
            if derives.split(',').any(|d| {
                !matches!(
                    d.trim(),
                    "Debug"
                        | "Clone"
                        | "Copy"
                        | "PartialEq"
                        | "Eq"
                        | "PartialOrd"
                        | "Ord"
                        | "Hash"
                        | "Default"
                )
            }) {
                reasons.insert("procedural_derive".into());
            }
        }
    }
    if node.kind() == "use_declaration" && text(node, source).starts_with("pub") {
        reasons.insert("public_reexport".into());
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        check_attributes(child, source, reasons);
    }
}

fn extract_references(root: Node<'_>, source: &str, symbols: &[SymbolRecord]) -> Vec<Reference> {
    fn visit(node: Node<'_>, source: &str, symbols: &[SymbolRecord], refs: &mut Vec<Reference>) {
        if node.kind() == "macro_invocation" {
            refs.push(Reference {
                name: text(node, source).into(),
                span: ByteSpan {
                    start: node.start_byte(),
                    end: node.end_byte(),
                },
                evidence: RefConfidence::Opaque {
                    reason: "macro expansion requires compiler".into(),
                },
            });
            return;
        }
        if matches!(node.kind(), "identifier" | "type_identifier") {
            let name = text(node, source);
            let candidates = symbols
                .iter()
                .filter(|s| s.key.name == name)
                .map(|s| s.key.clone())
                .collect();
            refs.push(Reference {
                name: name.into(),
                span: ByteSpan {
                    start: node.start_byte(),
                    end: node.end_byte(),
                },
                evidence: RefConfidence::Approximate {
                    candidates,
                    rationale:
                        "lexical name only; binding, shadowing and type resolution require compiler"
                            .into(),
                },
            });
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            visit(child, source, symbols, refs);
        }
    }
    let mut refs = Vec::new();
    visit(root, source, symbols, &mut refs);
    refs
}

pub fn diff_symbols(base: &Analysis, head: &Analysis) -> Vec<SymbolDelta> {
    let before: BTreeMap<_, _> = base.symbols.iter().map(|s| (&s.key, s)).collect();
    let after: BTreeMap<_, _> = head.symbols.iter().map(|s| (&s.key, s)).collect();
    let keys: BTreeSet<_> = before.keys().chain(after.keys()).copied().collect();
    keys.into_iter()
        .filter_map(|key| {
            let (kind, exposed) = match (before.get(key), after.get(key)) {
                (None, Some(s)) => (DeltaKind::Added, interface_exposed(s)),
                (Some(s), None) => (DeltaKind::Deleted, interface_exposed(s)),
                (Some(b), Some(h)) if b.signature_hash != h.signature_hash => (
                    DeltaKind::SignatureChanged,
                    interface_exposed(b) || interface_exposed(h),
                ),
                (Some(b), Some(h)) if b.body_hash != h.body_hash => (DeltaKind::BodyChanged, false),
                _ => return None,
            };
            Some(SymbolDelta {
                key: key.clone(),
                kind,
                api_surface_changed: exposed,
            })
        })
        .collect()
}

fn interface_exposed(record: &SymbolRecord) -> bool {
    // Trait implementation members cannot carry `pub`, yet associated types,
    // constants and impl availability participate in downstream interfaces.
    record.visibility.is_exposed()
        || record.key.kind == SymbolKind::Impl
        || record
            .key
            .container_path
            .iter()
            .any(|scope| scope.starts_with("impl:") && scope.contains(" for "))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cache_is_bound_to_path_and_source_and_evicts_old_entries() {
        let mut cache = AnalysisCache::new(2);
        let a = cache.analyze("src\\a.rs", "fn a() { 1; }").unwrap();
        let hit = cache.analyze("src/a.rs", "fn a() { 1; }").unwrap();
        assert!(Arc::ptr_eq(&a, &hit));
        let edited = cache.analyze("src/a.rs", "fn a() { 2; }").unwrap();
        assert_ne!(a.source_hash, edited.source_hash);
        let other_path = cache.analyze("src/b.rs", "fn a() { 1; }").unwrap();
        assert_eq!(other_path.symbols[0].key.file_path, "src/b.rs");
        let reloaded = cache.analyze("src/a.rs", "fn a() { 1; }").unwrap();
        assert!(!Arc::ptr_eq(&a, &reloaded));
        assert_eq!(cache.stats().hits, 1);
        assert_eq!(cache.stats().misses, 4);
        assert_eq!(cache.stats().evictions, 2);
        assert!(cache.analyze("../a.rs", "fn a() {}").is_err());
    }
    #[test]
    fn attached_trivia_and_prologue() {
        let source = "//! File docs\n#![allow(dead_code)]\n\n// detached\n\n/// Docs\n#[inline]\nfn a() {}\n";
        let parsed = analyze("src/lib.rs", source).unwrap();
        assert!(parsed.syntax_valid);
        assert_eq!(
            parsed.symbols[0].owned_span.text(source),
            "/// Docs\n#[inline]\nfn a() {}"
        );
        assert_eq!(parsed.symbols[0].key.name, "a");
    }
    #[test]
    fn literal_whitespace_affects_hash() {
        let a = analyze("x.rs", "fn a() { let _ = \"a b\"; }").unwrap();
        let b = analyze("x.rs", "fn a() { let _ = \"ab\"; }").unwrap();
        assert_eq!(diff_symbols(&a, &b)[0].kind, DeltaKind::BodyChanged);
    }
    #[test]
    fn signature_not_function_body() {
        let a = analyze("x.rs", "pub fn a(x: u8) -> u8 { x }").unwrap();
        let b = analyze("x.rs", "pub fn a(x: u8) -> u8 { x + 1 }").unwrap();
        assert!(!diff_symbols(&a, &b)[0].api_surface_changed);
        let c = analyze("x.rs", "pub fn a(x: u16) -> u16 { x }").unwrap();
        assert!(diff_symbols(&a, &c)[0].api_surface_changed);
    }
    #[test]
    fn invalid_and_opaque_reported() {
        for source in [
            "fn (",
            "#[cfg(test)] fn x() {}",
            "macro_rules! x { () => {} }",
            "use a::*;",
        ] {
            assert!(
                !analyze("x.rs", source).unwrap().opaque_reasons.is_empty(),
                "{source}"
            );
        }
    }

    #[test]
    fn trait_associated_type_is_interface_even_without_pub_on_member() {
        let before = "pub struct S; pub trait T { type Item; } impl T for S { type Item = u8; }";
        let after = before.replace("type Item = u8", "type Item = String");
        let deltas = diff_symbols(
            &analyze("lib.rs", before).unwrap(),
            &analyze("lib.rs", &after).unwrap(),
        );
        assert!(
            deltas
                .iter()
                .any(|d| d.key.name == "Item" && d.api_surface_changed)
        );
    }
}
