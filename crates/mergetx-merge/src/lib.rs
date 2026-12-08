//! Conservative three-way merge: original byte spans, never AST printing.
use mergetx_core::*;
use mergetx_lang_rust::{AnalysisCache, Entry, Scope, diff_symbols};
use std::collections::{BTreeMap, BTreeSet};

enum Failure {
    Conflict(Box<SymbolConflict>),
    Opaque(String),
}
type MergeResult<T> = Result<T, Failure>;

pub fn merge(path: &str, base: &str, ours: &str, theirs: &str) -> FileMergeOutcome {
    merge_cached(&mut AnalysisCache::default(), path, base, ours, theirs)
}

pub fn merge_cached(
    cache: &mut AnalysisCache,
    path: &str,
    base: &str,
    ours: &str,
    theirs: &str,
) -> FileMergeOutcome {
    let result = merge_inner(cache, path, base, ours, theirs);
    match result {
        Ok((source, api_surface_changed)) => FileMergeOutcome::Merged {
            source,
            api_surface_changed,
        },
        Err(Failure::Conflict(conflict)) => FileMergeOutcome::Conflict {
            conflict_class: ConflictClass::SameSymbolWriteWrite,
            conflicts: vec![*conflict],
        },
        Err(Failure::Opaque(fallback_reason)) => {
            FileMergeOutcome::OpaqueFallback { fallback_reason }
        }
    }
}

fn merge_inner(
    cache: &mut AnalysisCache,
    path: &str,
    base: &str,
    ours: &str,
    theirs: &str,
) -> MergeResult<(String, bool)> {
    let analyses =
        [base, ours, theirs].map(|source| cache.analyze(path, source).map_err(Failure::Opaque));
    let [b, o, t] = analyses;
    let (b, o, t) = (b?, o?, t?);
    if base == ours && base == theirs && !b.opaque_reasons.is_empty() {
        return Err(Failure::Opaque(b.opaque_reasons.join(", ")));
    }
    for analysis in [&b, &o, &t] {
        if analysis.opaque_reasons.iter().any(|r| {
            r == "non_rust_file"
                || r == "syntax_error_or_missing_node"
                || r == "opaque_file_attribute"
                || r.starts_with("ambiguous_or_duplicate_symbol")
        }) {
            return Err(Failure::Opaque(analysis.opaque_reasons.join(", ")));
        }
    }
    // Opaque symbols that are byte-identical on all sides are immutable
    // anchors. Their presence elsewhere in a file need not disable merging.
    for (analysis, source) in [(&b, base), (&o, ours), (&t, theirs)] {
        for symbol in &analysis.symbols {
            let raw = symbol.owned_span.text(source);
            let leading = &source[symbol.owned_span.start..symbol.decl_span.start];
            let guarded = symbol.has_opaque_syntax
                || (symbol.key.kind == SymbolKind::UseGroup
                    && (symbol.key.name.contains(['*', '{'])
                        || !leading.trim().is_empty()
                        || symbol.visibility.is_exposed()));
            if guarded
                && ![(&b, base), (&o, ours), (&t, theirs)]
                    .iter()
                    .all(|(other, src)| {
                        other
                            .symbols
                            .iter()
                            .any(|s| s.key == symbol.key && s.owned_span.text(src) == raw)
                    })
            {
                return Err(Failure::Opaque(format!(
                    "edited_opaque_symbol:{}",
                    symbol.key
                )));
            }
        }
    }
    let merged = merge_scope([&b.scope, &o.scope, &t.scope], [base, ours, theirs])?;
    let checked = cache.analyze(path, &merged).map_err(Failure::Opaque)?;
    if !checked.syntax_valid
        || checked
            .opaque_reasons
            .iter()
            .any(|r| r.starts_with("ambiguous_or_duplicate_symbol"))
    {
        return Err(Failure::Opaque(format!(
            "post_merge_invariant_failed:{:?}",
            checked.opaque_reasons
        )));
    }
    let base_keys: BTreeSet<_> = b.symbols.iter().map(|s| &s.key).collect();
    let ours_keys: BTreeSet<_> = o.symbols.iter().map(|s| &s.key).collect();
    let theirs_keys: BTreeSet<_> = t.symbols.iter().map(|s| &s.key).collect();
    let expected: BTreeSet<_> = ours_keys
        .union(&theirs_keys)
        .copied()
        .filter(|key| {
            !base_keys.contains(key) || (ours_keys.contains(key) && theirs_keys.contains(key))
        })
        .collect();
    let actual: BTreeSet<_> = checked.symbols.iter().map(|s| &s.key).collect();
    if expected != actual {
        return Err(Failure::Opaque("post_merge_symbol_set_mismatch".into()));
    }
    let api = diff_symbols(&b, &checked)
        .iter()
        .any(|d| d.api_surface_changed);
    Ok((merged, api))
}

fn entry_map(scope: &Scope) -> BTreeMap<&SymbolKey, &Entry> {
    scope
        .entries
        .iter()
        .map(|entry| (&entry.record.key, entry))
        .collect()
}

fn gaps(scope: &Scope, source: &str, anchors: &BTreeSet<&SymbolKey>) -> String {
    let mut result = String::new();
    let mut offset = scope.span.start;
    for (index, entry) in scope.entries.iter().enumerate() {
        let gap = &source[offset..entry.record.owned_span.start];
        if !gap.trim().is_empty() {
            let previous = scope.entries[..index]
                .iter()
                .rev()
                .map(|e| &e.record.key)
                .find(|k| anchors.contains(k))
                .map_or_else(|| "<start>".into(), ToString::to_string);
            let next = scope.entries[index..]
                .iter()
                .map(|e| &e.record.key)
                .find(|k| anchors.contains(k))
                .map_or_else(|| "<end>".into(), ToString::to_string);
            result.push_str(&format!("{previous}\0{}\0{next}\0", gap.trim()));
        }
        offset = entry.record.owned_span.end;
    }
    let gap = &source[offset..scope.span.end];
    if !gap.trim().is_empty() {
        let previous = scope
            .entries
            .iter()
            .rev()
            .map(|e| &e.record.key)
            .find(|k| anchors.contains(k))
            .map_or_else(|| "<start>".into(), ToString::to_string);
        result.push_str(&format!("{previous}\0{}\0<end>\0", gap.trim()));
    }
    // Whitespace around inserted/deleted symbols is formatting owned by Ours.
    // Every actual detached comment/prologue byte must agree on all sides.
    result
}

fn merge_scope(scopes: [&Scope; 3], sources: [&str; 3]) -> MergeResult<String> {
    let [base, ours, theirs] = scopes;
    let [bs, os, ts] = sources;
    let maps = scopes.map(entry_map);
    let [bm, om, tm] = &maps;
    let anchors = bm.keys().copied().collect();
    if gaps(base, bs, &anchors) != gaps(ours, os, &anchors)
        || gaps(base, bs, &anchors) != gaps(theirs, ts, &anchors)
    {
        return Err(Failure::Opaque(
            "detached_trivia_or_file_prologue_changed".into(),
        ));
    }
    for side in [ours, theirs] {
        let base_order: Vec<_> = base
            .entries
            .iter()
            .map(|e| &e.record.key)
            .filter(|k| side.entries.iter().any(|e| &e.record.key == *k))
            .collect();
        let side_order: Vec<_> = side
            .entries
            .iter()
            .map(|e| &e.record.key)
            .filter(|k| bm.contains_key(k))
            .collect();
        if base_order != side_order {
            return Err(Failure::Opaque("symbol_reordering_or_move".into()));
        }
        for deleted in base
            .entries
            .iter()
            .filter(|e| !side.entries.iter().any(|s| s.record.key == e.record.key))
        {
            if side.entries.iter().any(|s| {
                !bm.contains_key(&s.record.key)
                    && s.record.key.kind == deleted.record.key.kind
                    && s.record.key.kind != SymbolKind::UseGroup
            }) {
                return Err(Failure::Opaque(
                    "ambiguous_symbol_rename_or_replacement".into(),
                ));
            }
        }
    }
    let keys: BTreeSet<_> = maps.iter().flat_map(|m| m.keys().copied()).collect();
    let mut resolved = BTreeMap::new();
    for key in keys {
        let b = bm.get(key).copied();
        let o = om.get(key).copied();
        let t = tm.get(key).copied();
        let bt = b.map(|e| e.record.owned_span.text(bs));
        let ot = o.map(|e| e.record.owned_span.text(os));
        let tt = t.map(|e| e.record.owned_span.text(ts));
        let chosen = if ot == tt || tt == bt {
            ot.map(str::to_owned)
        } else if ot == bt {
            tt.map(str::to_owned)
        } else if let (Some(b), Some(o), Some(t)) = (b, o, t) {
            if let (Some(bb), Some(ob), Some(tb)) = (&b.body, &o.body, &t.body) {
                let headers = [(b, bb, bs), (o, ob, os), (t, tb, ts)].map(|(e, body, src)| {
                    (
                        &src[e.record.owned_span.start..body.span.start],
                        &src[body.span.end..e.record.owned_span.end],
                    )
                });
                let header = if headers[1] == headers[2] || headers[2] == headers[0] {
                    headers[1]
                } else if headers[1] == headers[0] {
                    headers[2]
                } else {
                    return Err(conflict(key, bt, ot, tt, "container_header_write_write"));
                };
                let body = merge_scope([bb, ob, tb], sources)?;
                Some(format!("{}{}{}", header.0, body, header.1))
            } else {
                return Err(conflict(key, bt, ot, tt, "same_symbol_write_write"));
            }
        } else {
            return Err(conflict(key, bt, ot, tt, "delete_modify_or_concurrent_add"));
        };
        resolved.insert(key, chosen);
    }
    let mut additions: BTreeMap<Option<&SymbolKey>, Vec<&SymbolKey>> = BTreeMap::new();
    for (index, entry) in theirs.entries.iter().enumerate() {
        let key = &entry.record.key;
        if !bm.contains_key(key) && !om.contains_key(key) {
            let next = theirs.entries[index + 1..]
                .iter()
                .map(|e| &e.record.key)
                .find(|k| om.contains_key(k));
            additions.entry(next).or_default().push(key);
        }
    }
    let newline = if os.contains("\r\n") { "\r\n" } else { "\n" };
    let mut output = String::new();
    let mut offset = ours.span.start;
    if ours.entries.is_empty() {
        // File prologue / body trivia stay ahead of the first inserted item.
        output.push_str(&os[ours.span.start..ours.span.end]);
        offset = ours.span.end;
    }
    for entry in &ours.entries {
        output.push_str(&os[offset..entry.record.owned_span.start]);
        if let Some(added) = additions.get(&Some(&entry.record.key)) {
            for key in added {
                append_item(
                    &mut output,
                    resolved.get(key).and_then(|s| s.as_deref()),
                    newline,
                );
            }
        }
        if let Some(Some(source)) = resolved.get(&entry.record.key) {
            output.push_str(source);
        }
        offset = entry.record.owned_span.end;
    }
    if let Some(added) = additions.get(&None) {
        for key in added {
            append_item(
                &mut output,
                resolved.get(key).and_then(|s| s.as_deref()),
                newline,
            );
        }
    }
    output.push_str(&os[offset..ours.span.end]);
    // Check the expected immediate symbol set; nested scopes check recursively.
    let expected: BTreeSet<_> = resolved
        .iter()
        .filter(|(_, value)| value.is_some())
        .map(|(key, _)| (*key).clone())
        .collect();
    if expected.len() != resolved.values().filter(|v| v.is_some()).count() {
        return Err(Failure::Opaque("duplicate_symbol_after_merge".into()));
    }
    Ok(output)
}

fn append_item(output: &mut String, item: Option<&str>, newline: &str) {
    if let Some(item) = item {
        if !output.is_empty() && !output.ends_with('\n') {
            output.push_str(newline);
        }
        output.push_str(item);
        output.push_str(newline);
    }
}

fn conflict(
    key: &SymbolKey,
    base: Option<&str>,
    ours: Option<&str>,
    theirs: Option<&str>,
    reason: &str,
) -> Failure {
    Failure::Conflict(Box::new(SymbolConflict {
        symbol_key: key.to_string(),
        reason: reason.into(),
        signature_before: None,
        signature_after: None,
        base_snippet: base.map(str::to_owned),
        ours_snippet: ours.map(str::to_owned),
        theirs_snippet: theirs.map(str::to_owned),
        affected_callsites: Vec::new(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cached_merges_match_fresh_results_across_branch_orders() {
        let mut cache = AnalysisCache::new(8);
        let base = "fn a() {}\nfn b() {}\n";
        let ours = "fn a() { 1; }\nfn b() {}\n";
        let theirs = "fn a() {}\nfn b() { 2; }\n";
        for (o, t) in [(ours, theirs), (theirs, ours), (ours, ours), (ours, base)] {
            assert_eq!(
                serde_json::to_value(merge_cached(&mut cache, "x.rs", base, o, t)).unwrap(),
                serde_json::to_value(merge("x.rs", base, o, t)).unwrap()
            );
        }
        assert!(cache.stats().hits > 0);
    }
    fn merged(base: &str, ours: &str, theirs: &str) -> String {
        match merge("src/lib.rs", base, ours, theirs) {
            FileMergeOutcome::Merged { source, .. } => source,
            other => panic!("expected merge: {other:?}"),
        }
    }
    #[test]
    fn independent_functions_and_trivia_are_lossless() {
        let base =
            "//! docs\n\n// Section\n\n/// Alpha\n#[inline]\nfn a() { }\n\n/// Beta\nfn b() { }\n";
        let ours = base.replace("fn a() { }", "fn a() { let _ = 1; }");
        let theirs = base.replace("fn b() { }", "fn b() { let _ = 2; }");
        let output = merged(base, &ours, &theirs);
        assert_eq!(output, ours.replace("fn b() { }", "fn b() { let _ = 2; }"));
    }
    #[test]
    fn independent_methods_and_additions() {
        let base = "struct S;\nimpl S {\n    /// original\n    fn a() {}\n}\n";
        let ours = base.replace("    fn a() {}", "    fn a() { let _ = 1; }");
        let theirs = base.replace(
            "\n}",
            "\n    /// New method\n    #[inline]\n    fn b() {}\n}",
        );
        let output = merged(base, &ours, &theirs);
        assert!(output.contains("    fn a() { let _ = 1; }"));
        assert!(output.contains("    /// New method\n    #[inline]\n    fn b() {}"));
    }
    #[test]
    fn imports_and_same_anchor_additions() {
        let output = merged(
            "fn a() {}\n",
            "use a::A;\nfn a() {}\nfn b() {}\n",
            "use b::B;\nfn a() {}\nfn c() {}\n",
        );
        for s in ["use a::A;", "use b::B;", "fn a()", "fn b()", "fn c()"] {
            assert_eq!(output.matches(s).count(), 1, "{output}");
        }
    }
    #[test]
    fn same_symbol_is_conflict() {
        assert!(matches!(
            merge(
                "x.rs",
                "fn a() {}",
                "fn a() { let _ = 1; }",
                "fn a() { let _ = 2; }"
            ),
            FileMergeOutcome::Conflict { .. }
        ));
    }
    #[test]
    fn delete_modify_is_conflict() {
        assert!(matches!(
            merge("x.rs", "fn a() {}", "", "fn a() { let _ = 2; }"),
            FileMergeOutcome::Conflict { .. }
        ));
    }
    #[test]
    fn opaque_boundaries_fail_closed() {
        for source in [
            "#[cfg(test)] fn a() {}",
            "macro_rules! a { () => {} }",
            "fn a( {",
            "use a::*;",
            "fn a() { x!(); }",
        ] {
            assert!(
                matches!(
                    merge(
                        "x.rs",
                        source,
                        &format!("{source}\nfn added() {{}}"),
                        &source.replace("a", "b")
                    ),
                    FileMergeOutcome::OpaqueFallback { .. }
                ),
                "{source}"
            );
        }
        assert!(matches!(
            merge("Cargo.toml", "", "", ""),
            FileMergeOutcome::OpaqueFallback { .. }
        ));
    }
    #[test]
    fn detached_comment_edit_is_explicit() {
        assert!(matches!(
            merge(
                "x.rs",
                "// section\n\nfn a() {}",
                "// changed\n\nfn a() {}",
                "// section\n\nfn a() {}"
            ),
            FileMergeOutcome::OpaqueFallback { .. }
        ));
    }
    #[test]
    fn nested_mods() {
        let base = "mod inner {\nfn a() {}\nfn b() {}\n}\n";
        let output = merged(
            base,
            &base.replace("fn a() {}", "fn a() { let _ = 1; }"),
            &base.replace("fn b() {}", "fn b() { let _ = 2; }"),
        );
        assert!(output.contains("let _ = 1"));
        assert!(output.contains("let _ = 2"));
    }
    #[test]
    fn struct_and_enum_dual_writes_conflict() {
        for (base, ours, theirs) in [
            (
                "pub struct S { a: u8 }",
                "pub struct S { a: u8, b: u8 }",
                "pub struct S { a: u8, c: u8 }",
            ),
            ("enum E { A }", "enum E { A, B }", "enum E { A, C }"),
        ] {
            assert!(matches!(
                merge("x.rs", base, ours, theirs),
                FileMergeOutcome::Conflict { .. }
            ));
        }
    }
    #[test]
    fn utf8_and_crlf_are_preserved() {
        let base = "//! 模块\r\n\r\n/// 中文说明\r\nfn a() {}\r\nfn b() {}\r\n";
        let ours = base.replace("fn a() {}", "fn a() { let _ = \"你好\"; }");
        let theirs = base.replace("fn b() {}", "fn b() { let _ = \"世界\"; }");
        assert_eq!(
            merged(base, &ours, &theirs),
            ours.replace("fn b() {}", "fn b() { let _ = \"世界\"; }")
        );
    }

    #[test]
    fn insertion_keeps_file_prologue_ahead_of_first_symbol() {
        let base = "//! file docs\n#![allow(dead_code)]\n";
        let output = merged(base, base, &format!("{base}\n/// Added\nfn a() {{}}\n"));
        assert!(output.starts_with(base));
        assert!(output.contains("/// Added\nfn a() {}"));
    }

    #[test]
    fn unchanged_opaque_anchor_is_retained_but_edits_fallback() {
        let base = "macro_rules! routes { () => {} }\nfn a() {}\nfn b() {}\n";
        let output = merged(
            base,
            &base.replace("fn a() {}", "fn a() { let _ = 1; }"),
            &base.replace("fn b() {}", "fn b() { let _ = 2; }"),
        );
        assert!(output.starts_with("macro_rules! routes { () => {} }"));
        assert!(matches!(
            merge(
                "x.rs",
                base,
                &base.replace("=> {}", "=> { 1 }"),
                &base.replace("fn b() {}", "fn b() { let _ = 2; }")
            ),
            FileMergeOutcome::OpaqueFallback { .. }
        ));
        let base = "#![cfg(feature = \"a\")]\nfn a() {}\nfn b() {}\n";
        assert!(matches!(
            merge(
                "x.rs",
                base,
                &base.replace("fn a() {}", "fn a() { let _ = 1; }"),
                &base.replace("fn b() {}", "fn b() { let _ = 2; }")
            ),
            FileMergeOutcome::OpaqueFallback { .. }
        ));
    }
}
