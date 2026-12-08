//! Offline evidence runner. Source bytes and raw logs stay in target/gate1-runs.
use mergetx_core::*;
use mergetx_lang_rust::{Analysis, AnalysisCache, analyze, diff_symbols};
use mergetx_tx::Engine;
use mergetx_verify::{
    process::{Limits, Output, run},
    verify,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Deserialize)]
struct Inputs {
    history: Vec<History>,
    medium: Vec<Source>,
}
#[derive(Deserialize)]
struct History {
    id: String,
    repository: String,
    path: String,
    base: String,
    ours: String,
    theirs: Option<String>,
}
#[derive(Deserialize)]
struct Source {
    path: String,
    source: String,
}
#[derive(Deserialize)]
struct Skews {
    cases: Vec<Skew>,
}
#[derive(Deserialize)]
struct Skew {
    id: String,
    api_base: String,
    api_upstream: String,
    candidate_callsite: String,
    expected_code: String,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn distribution(mut values: Vec<f64>) -> Value {
    values.sort_by(f64::total_cmp);
    if values.is_empty() {
        return json!({"count": 0});
    }
    let n = values.len();
    let median = if n.is_multiple_of(2) {
        (values[n / 2 - 1] + values[n / 2]) / 2.0
    } else {
        values[n / 2]
    };
    let mean = values.iter().sum::<f64>() / n as f64;
    json!({"count": n, "min": values[0], "p10": values[(n-1)/10], "median": median,
        "p90": values[(n-1)*9/10], "max": values[n-1], "mean": mean,
        "variance": values.iter().map(|v| (v-mean).powi(2)).sum::<f64>() / n as f64})
}
fn execute(program: &str, args: &[&str], root: &Path) -> Result<Output> {
    Ok(run(program, args, root, &[], None, &Limits::default())?)
}
fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = execute("git", args, root)?;
    if !output.success {
        return Err(format!("git {args:?}: {}", String::from_utf8_lossy(&output.stderr)).into());
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}
fn outcome(result: &FileMergeOutcome) -> &str {
    match result {
        FileMergeOutcome::Merged { .. } => "merged",
        FileMergeOutcome::Conflict { .. } => "conflict",
        FileMergeOutcome::OpaqueFallback { .. } => "opaque_fallback",
    }
}

// Classification uses input syntax and changed regions, never merger outcome.
fn exclusions(before: &Analysis, after: &Analysis, bs: &str, hs: &str) -> Vec<String> {
    let mut reasons = Vec::new();
    if !before.syntax_valid || !after.syntax_valid {
        reasons.push("invalid_input_syntax".into());
    }
    if before
        .opaque_reasons
        .iter()
        .chain(&after.opaque_reasons)
        .any(|r| r == "opaque_file_attribute")
    {
        reasons.push("opaque_file_attribute".into());
    }
    let deltas = diff_symbols(before, after);
    for delta in &deltas {
        for (a, src) in [(before, bs), (after, hs)] {
            if let Some(s) = a.symbols.iter().find(|s| s.key == delta.key) {
                let leading = &src[s.owned_span.start..s.decl_span.start];
                if s.has_opaque_syntax
                    || s.key.kind == SymbolKind::MacroDef
                    || (s.key.kind == SymbolKind::UseGroup
                        && (s.visibility.is_exposed()
                            || s.key.name.contains(['*', '{'])
                            || !leading.trim().is_empty()))
                {
                    reasons.push("edited_macro_cfg_procedural_or_complex_import".into());
                }
            }
        }
    }
    if deltas.iter().any(|d| d.kind == DeltaKind::Deleted)
        && deltas.iter().any(|d| d.kind == DeltaKind::Added)
    {
        reasons.push("possible_rename_or_replacement".into());
    }
    let retained_before: Vec<_> = before
        .symbols
        .iter()
        .filter(|s| after.symbols.iter().any(|h| h.key == s.key))
        .map(|s| &s.key)
        .collect();
    let retained_after: Vec<_> = after
        .symbols
        .iter()
        .filter(|s| before.symbols.iter().any(|b| b.key == s.key))
        .map(|s| &s.key)
        .collect();
    if retained_before != retained_after {
        reasons.push("symbol_move_or_reordering".into());
    }
    fn trivia(a: &Analysis, src: &str) -> String {
        let mut bytes = String::new();
        let mut offset = 0;
        for e in &a.scope.entries {
            bytes.push_str(
                &src[offset..e.record.owned_span.start]
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect::<String>(),
            );
            offset = e.record.owned_span.end;
        }
        bytes.push_str(
            &src[offset..]
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>(),
        );
        bytes
    }
    if trivia(before, bs) != trivia(after, hs) {
        reasons.push("detached_trivia_or_prologue_edit".into());
    }
    reasons.sort();
    reasons.dedup();
    reasons
}

fn fidelity(
    before: &Analysis,
    sides: [(&Analysis, &str); 2],
    after: &Analysis,
    base: &str,
    merged: &str,
) -> bool {
    before.symbols.iter().all(|symbol| {
        let raw = symbol.owned_span.text(base);
        !sides.iter().all(|(a, s)| {
            a.symbols
                .iter()
                .any(|h| h.key == symbol.key && h.owned_span.text(s) == raw)
        }) || after
            .symbols
            .iter()
            .any(|h| h.key == symbol.key && h.owned_span.text(merged) == raw)
    })
}

fn static_history(inputs: &[History]) -> Result<Value> {
    let mut rows = Vec::new();
    let mut cache = AnalysisCache::default();
    for case in inputs {
        let peer = case.theirs.clone().unwrap_or_else(|| {
            format!(
                "{}\n#[allow(dead_code)]\nfn __mergetx_peer_{}() {{}}\n",
                case.base,
                case.id.replace('-', "_")
            )
        });
        let b = cache.analyze(&case.path, &case.base)?;
        let o = cache.analyze(&case.path, &case.ours)?;
        let t = cache.analyze(&case.path, &peer)?;
        let mut excluded = exclusions(&b, &o, &case.base, &case.ours);
        excluded.extend(exclusions(&b, &t, &case.base, &peer));
        excluded.sort();
        excluded.dedup();
        let result =
            mergetx_merge::merge_cached(&mut cache, &case.path, &case.base, &case.ours, &peer);
        let mut preserved = true;
        let mut valid = true;
        if let FileMergeOutcome::Merged { source, .. } = &result {
            let merged = cache.analyze(&case.path, source)?;
            valid = merged.syntax_valid;
            preserved = fidelity(
                &b,
                [(&o, &case.ours), (&t, &peer)],
                &merged,
                &case.base,
                source,
            );
        }
        rows.push(json!({"id": case.id, "repository": case.repository, "path": case.path,
            "observed_concurrent_history": case.theirs.is_some(),
            "whitelist_eligible": excluded.is_empty(), "exclusions": excluded,
            "outcome": outcome(&result), "fallback_reason": match &result { FileMergeOutcome::OpaqueFallback { fallback_reason } => Some(fallback_reason), _ => None },
            "unchanged_symbol_fidelity": preserved, "merge_syntax_valid": valid}));
    }
    let eligible = rows
        .iter()
        .filter(|r| r["whitelist_eligible"] == true)
        .count();
    let unexpected = rows
        .iter()
        .filter(|r| r["whitelist_eligible"] == true && r["outcome"] == "opaque_fallback")
        .count();
    let concurrent: Vec<_> = rows
        .iter()
        .filter(|r| r["observed_concurrent_history"] == true)
        .collect();
    let concurrent_eligible = concurrent
        .iter()
        .filter(|r| r["whitelist_eligible"] == true)
        .count();
    let concurrent_fallbacks = concurrent
        .iter()
        .filter(|r| r["whitelist_eligible"] == true && r["outcome"] == "opaque_fallback")
        .count();
    Ok(
        json!({"workload": "historical edits with semi-synthetic independent peer", "case_count": rows.len(),
        "eligible_cases": eligible, "unexpected_fallback_count": unexpected,
        "unexpected_fallback_rate": if eligible > 0 { Some(unexpected as f64 / eligible as f64) } else { None },
        "observed_concurrent_history_cases": concurrent.len(), "observed_concurrent_eligible_cases": concurrent_eligible,
        "observed_concurrent_unexpected_fallback_rate": if concurrent_eligible > 0 { Some(concurrent_fallbacks as f64 / concurrent_eligible as f64) } else { None },
        "all_sample_fallback_count": rows.iter().filter(|r| r["outcome"] == "opaque_fallback").count(),
        "fidelity_failures": rows.iter().filter(|r| r["unchanged_symbol_fidelity"] == false).count(),
        "syntax_failures": rows.iter().filter(|r| r["merge_syntax_valid"] == false).count(), "rows": rows}),
    )
}

fn symbol_history(inputs: &[History]) -> Result<Value> {
    let mut rows = Vec::new();
    let mut counts = BTreeMap::<String, usize>::new();
    let mut cache = AnalysisCache::default();
    for case in inputs.iter().filter(|c| c.theirs.is_none()) {
        let b = cache.analyze(&case.path, &case.base)?;
        let h = cache.analyze(&case.path, &case.ours)?;
        if !b.syntax_valid || !h.syntax_valid {
            continue;
        }
        for delta in diff_symbols(&b, &h) {
            let count = counts.entry(case.repository.clone()).or_default();
            if *count >= 40 {
                break;
            }
            if !matches!(delta.key.kind, SymbolKind::Fn | SymbolKind::Method) {
                continue;
            }
            let (Some(before), Some(after)) = (
                b.symbols.iter().find(|s| s.key == delta.key),
                h.symbols.iter().find(|s| s.key == delta.key),
            ) else {
                continue;
            };
            if before.has_opaque_syntax || after.has_opaque_syntax {
                continue;
            }
            let ours = format!(
                "{}{}{}",
                &case.base[..before.owned_span.start],
                after.owned_span.text(&case.ours),
                &case.base[before.owned_span.end..]
            );
            let theirs = format!(
                "{}\nfn __mergetx_history_peer_{}() {{}}\n",
                case.base, count
            );
            let o = cache.analyze(&case.path, &ours)?;
            let t = cache.analyze(&case.path, &theirs)?;
            let mut excluded = Vec::<String>::new();
            if b.opaque_reasons
                .iter()
                .any(|r| r == "opaque_file_attribute")
            {
                excluded.push("opaque_file_attribute".into());
            }
            for entry in &b.symbols {
                if matches!(entry.key.kind, SymbolKind::Impl | SymbolKind::ModDecl)
                    && entry.owned_span.start <= before.owned_span.start
                    && entry.owned_span.end >= before.owned_span.end
                {
                    if entry.has_opaque_syntax {
                        excluded.push("opaque_enclosing_scope".into());
                    }
                    let header = &case.base[entry.owned_span.start..entry.decl_span.start];
                    if header.contains("#[") {
                        excluded.push("attributed_enclosing_scope".into());
                    }
                }
            }
            let result =
                mergetx_merge::merge_cached(&mut cache, &case.path, &case.base, &ours, &theirs);
            let (mut valid, mut preserved) = (true, true);
            if let FileMergeOutcome::Merged { source, .. } = &result {
                let merged = cache.analyze(&case.path, source)?;
                valid = merged.syntax_valid;
                preserved = fidelity(
                    &b,
                    [(&o, &ours), (&t, &theirs)],
                    &merged,
                    &case.base,
                    source,
                );
            }
            rows.push(json!({"id": format!("{}-symbol-{}", case.id, count), "repository": case.repository,
                "path": case.path, "symbol": delta.key.to_string(), "delta_kind": delta.kind,
                "replay_sha256": hex(&hash_bytes(&ours)), "whitelist_eligible": excluded.is_empty(), "exclusions": excluded,
                "outcome": outcome(&result), "fallback_reason": match result { FileMergeOutcome::OpaqueFallback { fallback_reason } => Some(fallback_reason), _ => None },
                "unchanged_symbol_fidelity": preserved, "merge_syntax_valid": valid}));
            *count += 1;
        }
    }
    let eligible = rows
        .iter()
        .filter(|r| r["whitelist_eligible"] == true)
        .count();
    let unexpected = rows
        .iter()
        .filter(|r| r["whitelist_eligible"] == true && r["outcome"] == "opaque_fallback")
        .count();
    Ok(
        json!({"workload": "first 40 same-key nonmacro function/method edits per repository, replayed individually into their original file; independent semi-synthetic peer; original multi-symbol task coverage reported separately",
        "eligible_cases": eligible, "case_count": rows.len(), "unexpected_fallback_count": unexpected,
        "unexpected_fallback_rate": if eligible > 0 { Some(unexpected as f64/eligible as f64) } else { None },
        "fidelity_failures": rows.iter().filter(|r| r["unchanged_symbol_fidelity"] == false).count(),
        "syntax_failures": rows.iter().filter(|r| r["merge_syntax_valid"] == false).count(), "rows": rows}),
    )
}

fn editable(a: &Analysis, src: &str) -> Option<(usize, String)> {
    if !a.syntax_valid
        || a.opaque_reasons
            .iter()
            .any(|r| r == "opaque_file_attribute" || r.starts_with("ambiguous_or_duplicate_symbol"))
    {
        return None;
    }
    a.symbols
        .iter()
        .filter(|s| {
            matches!(s.key.kind, SymbolKind::Fn | SymbolKind::Method)
                && !s.has_opaque_syntax
                && !a.symbols.iter().any(|parent| {
                    parent.has_opaque_syntax
                        && parent.owned_span.start <= s.owned_span.start
                        && parent.owned_span.end >= s.owned_span.end
                })
        })
        .find_map(|s| {
            let decl = s.decl_span.text(src);
            let brace = decl.find('{')?;
            if decl[..brace].contains("const {") {
                return None;
            }
            Some((s.decl_span.start + brace + 1, s.key.to_string()))
        })
}
fn insert(src: &str, at: usize, addition: &str) -> String {
    format!("{}{}{}", &src[..at], addition, &src[at..])
}

fn medium(files: &[Source]) -> Result<Value> {
    let mut cache = AnalysisCache::default();
    let start = Instant::now();
    let mut candidates = Vec::new();
    let mut invalid = 0;
    for (index, file) in files.iter().enumerate() {
        let a = cache.analyze(&file.path, &file.source)?;
        invalid += usize::from(!a.syntax_valid);
        if let Some(edit) = editable(&a, &file.source) {
            candidates.push((index, edit));
        }
    }
    let cold_ms = start.elapsed().as_secs_f64() * 1000.0;
    let mut rows = Vec::new();
    for i in 0..12.min(candidates.len()) {
        let (index, (at, symbol)) = &candidates
            [i * (candidates.len() - 1) / 11.min(candidates.len().saturating_sub(1)).max(1)];
        let file = &files[*index];
        for repeat in 0..5 {
            let ours = insert(
                &file.source,
                *at,
                &format!(" let _ = {}u32; ", i * 5 + repeat),
            );
            let theirs = format!(
                "{}\n#[allow(dead_code)]\nfn __mergetx_increment_{i}_{repeat}() {{}}\n",
                file.source
            );
            let before = cache.stats();
            let start = Instant::now();
            // Inspect all repository content identities, then parse only misses.
            for src in files {
                cache.analyze(&src.path, &src.source)?;
            }
            let result =
                mergetx_merge::merge_cached(&mut cache, &file.path, &file.source, &ours, &theirs);
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            let after = cache.stats();
            rows.push(json!({"path": file.path, "symbol": symbol, "source_bytes": file.source.len(), "repeat": repeat,
                "elapsed_ms": ms, "outcome": outcome(&result), "cache_hits": after.hits-before.hits,
                "cache_misses": after.misses-before.misses}));
        }
    }
    Ok(
        json!({"repository_rust_files": files.len(), "parseable_repository_rust_files": files.len()-invalid,
        "repository_source_bytes": files.iter().map(|f| f.source.len()).sum::<usize>(),
        "cache_mode": "process-local content-addressed full-file analyses; new edits on every repetition; full repository identity scan timed; no Cargo or Git process time",
        "cold_initial_index_ms": cold_ms, "invalid_source_files": invalid,
        "incremental_ms": distribution(rows.iter().filter_map(|r| r["elapsed_ms"].as_f64()).collect()),
        "nonmerged_count": rows.iter().filter(|r| r["outcome"] != "merged").count(), "cache": cache.stats(), "rows": rows}),
    )
}

fn fixture(root: &Path, files: &[(&str, &str)]) -> Result<()> {
    fs::create_dir_all(root)?;
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"gate1-fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n[workspace]\n",
    )?;
    fs::write(
        root.join("Cargo.lock"),
        "version = 4\n[[package]]\nname = \"gate1-fixture\"\nversion = \"0.0.0\"\n",
    )?;
    for (path, contents) in files {
        let path = root.join(path);
        fs::create_dir_all(path.parent().ok_or("file has no parent")?)?;
        fs::write(path, contents)?;
    }
    git(root, &["init", "-b", "main"])?;
    git(root, &["config", "user.name", "mergetx benchmark"])?;
    git(root, &["config", "user.email", "benchmark@localhost"])?;
    git(root, &["config", "core.autocrlf", "false"])?;
    git(root, &["add", "."])?;
    git(root, &["commit", "-m", "frozen base"])?;
    git(root, &["branch", "integration"])?;
    Ok(())
}
fn head_with(root: &Path, base: &str, branch: &str, path: &str, contents: &str) -> Result<String> {
    git(root, &["checkout", "-B", branch, base])?;
    fs::write(root.join(path), contents)?;
    git(root, &["add", path])?;
    git(root, &["commit", "-m", branch])?;
    git(root, &["rev-parse", "HEAD"])
}
fn baseline(root: &Path, base: &str, ours: &str, theirs: &str) -> Result<Vec<u8>> {
    for (path, bytes) in [
        ("baseline-base", base),
        ("baseline-ours", ours),
        ("baseline-theirs", theirs),
    ] {
        fs::write(root.join(path), bytes)?;
    }
    let output = run(
        "git",
        &[
            "merge-file",
            "-p",
            "baseline-ours",
            "baseline-base",
            "baseline-theirs",
        ],
        root,
        &[],
        None,
        &Limits::default(),
    )?;
    Ok(output.stdout)
}

fn real_slices(cases: &[History], raw: &Path) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    for case in cases {
        let a = analyze(&case.path, &case.base)?;
        let Some((at, symbol)) = editable(&a, &case.base) else {
            continue;
        };
        let root = raw.join(format!("slice-real-{}", case.id));
        let path = if case.path == "src/lib.rs" {
            "src/lib.rs"
        } else {
            &case.path
        };
        let mut files = vec![(path, case.base.as_str())];
        if path != "src/lib.rs" {
            files.push(("src/lib.rs", ""));
        }
        fixture(&root, &files)?;
        let base = git(&root, &["rev-parse", "HEAD"])?;
        let mut engine = Engine::open(&root)?;
        let tx = engine.begin("refs/heads/integration", None, "begin")?;
        let ours = insert(&case.base, at, " let _ = 1u32; ");
        let theirs = insert(&case.base, at, " let _ = 2u32; ");
        let structural = mergetx_merge::merge(path, &case.base, &ours, &theirs);
        if !matches!(structural, FileMergeOutcome::Conflict { .. }) {
            rows.push(json!({"id": format!("real-{}", case.id), "kind": "real_source_same_symbol_injection",
                "path": case.path, "symbol": symbol, "outcome": outcome(&structural), "included_in_distribution": false}));
            continue;
        }
        let upstream = head_with(&root, &base, "upstream", path, &ours)?;
        git(
            &root,
            &["update-ref", "refs/heads/integration", &upstream, &base],
        )?;
        let head = head_with(&root, &base, "candidate", path, &theirs)?;
        let result = engine.prepare(&tx.tx_id, &head)?;
        let blocked = result.state == TxState::ConflictDetected
            && git(&root, &["rev-parse", "integration"])? == upstream;
        if !blocked {
            return Err(format!("real conflict was not blocked: {} {result:?}", case.id).into());
        }
        let slice = engine.slice(&tx.tx_id)?;
        fs::write(root.join("slice.json"), &slice)?;
        let markers = baseline(&root, &case.base, &ours, &theirs)?;
        let full = markers;
        fs::write(root.join("baseline.txt"), &full)?;
        rows.push(json!({"id": format!("real-{}", case.id), "kind": "real_source_same_symbol_injection", "path": case.path,
            "included_in_distribution": true,
            "symbol": symbol, "source_sha256": hex(&hash_bytes(&case.base)), "baseline_bytes": full.len(),
            "slice_bytes": slice.len(), "reduction": 1.0-slice.len() as f64/full.len() as f64,
            "blocked_before_ref_update": blocked, "compiler_oracle": "not_applicable_structural_conflict",
            "truncated": serde_json::from_str::<ConflictSlice>(&slice)?.recompute_contract.truncated}));
        if rows
            .iter()
            .filter(|r| r["included_in_distribution"] == true)
            .count()
            == 40
        {
            break;
        }
    }
    Ok(rows)
}

fn repaired(case: &Skew) -> String {
    let variant = case.id.rsplit('-').next().unwrap_or("0");
    if case.id.starts_with("parameter-") {
        case.candidate_callsite.replace("(1)", "(1, 0)")
    } else if case.id.starts_with("return_type-") {
        let call = format!("api::build_{variant}()");
        case.candidate_callsite
            .replace(&call, &format!("{call}.len() as u8"))
    } else if case.id.starts_with("struct_field-") {
        case.candidate_callsite
            .replace("a: 1", &format!("a: 1, b{variant}: 0"))
    } else if case.id.starts_with("enum_variant-") {
        case.candidate_callsite.replace(
            "api::E::A => 1",
            &format!("api::E::A => 1, api::E::B{variant} => 2"),
        )
    } else {
        "pub mod api;\npub fn caller() -> u8 { 1 }\n".into()
    }
}

fn api_slices(raw: &Path) -> Result<Vec<Value>> {
    let cases: Skews = serde_json::from_str(include_str!("../../../benchmarks/api-skew.json"))?;
    let mut rows = Vec::new();
    let cache = raw.join("api-cargo-cache");
    for case in cases.cases {
        let root = raw.join(format!("slice-api-{}", case.id));
        fixture(
            &root,
            &[
                ("src/lib.rs", "pub mod api;\n"),
                ("src/api.rs", &case.api_base),
            ],
        )?;
        let base = git(&root, &["rev-parse", "HEAD"])?;
        let mut engine = Engine::open(&root)?;
        let tx = engine.begin("refs/heads/integration", None, "begin")?;
        let upstream = head_with(&root, &base, "upstream", "src/api.rs", &case.api_upstream)?;
        git(
            &root,
            &["update-ref", "refs/heads/integration", &upstream, &base],
        )?;
        let head = head_with(
            &root,
            &base,
            "candidate",
            "src/lib.rs",
            &case.candidate_callsite,
        )?;
        let result = engine.prepare(&tx.tx_id, &head)?;
        let blocked = result.state == TxState::ConflictDetected
            && git(&root, &["rev-parse", "integration"])? == upstream;
        let expected_error = result.verification.as_ref().is_some_and(|v| {
            v.diagnostics
                .iter()
                .any(|d| d.code.as_deref() == Some(&case.expected_code))
        });
        if !blocked || !expected_error {
            return Err(format!("skew oracle failed: {} {result:?}", case.id).into());
        }
        let slice_json = engine.slice(&tx.tx_id)?;
        let slice: ConflictSlice = serde_json::from_str(&slice_json)?;
        fs::write(root.join("slice.json"), &slice_json)?;
        // Native text merging is green for a cross-file skew. Baseline B must
        // receive both affected complete files and the unabridged compiler error.
        git(&root, &["checkout", "-B", "baseline", &upstream])?;
        fs::write(root.join("src/lib.rs"), &case.candidate_callsite)?;
        let out = run(
            "cargo",
            &[
                "check",
                "--all-targets",
                "--locked",
                "--message-format=json",
            ],
            &root,
            &[
                ("CARGO_TARGET_DIR", cache.to_str().ok_or("cache path")?),
                ("CARGO_TERM_COLOR", "never"),
            ],
            None,
            &Limits::default(),
        )?;
        if out.success {
            return Err("baseline unexpectedly compiled a skew".into());
        }
        fs::write(root.join("baseline-cargo.jsonl"), &out.stdout)?;
        fs::write(root.join("baseline-cargo.stderr"), &out.stderr)?;
        let rendered: String = out
            .stdout
            .split(|b| *b == b'\n')
            .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
            .filter(|v| v["reason"] == "compiler-message")
            .filter_map(|v| v["message"]["rendered"].as_str().map(str::to_owned))
            .collect();
        let source_bytes = case.api_upstream.len() + case.candidate_callsite.len();
        let human_bytes = source_bytes + rendered.len();
        let transport_bytes = source_bytes + out.stdout.len() + out.stderr.len();
        // Deterministic fixture repair measures contract sufficiency only. It
        // is deliberately not reported as Agent success or token savings.
        let repair = repaired(&case);
        let before = analyze("src/lib.rs", &case.candidate_callsite)?;
        let after = analyze("src/lib.rs", &repair)?;
        let respects_contract = slice
            .recompute_contract
            .allowed_files
            .contains(&"src/lib.rs".into())
            && diff_symbols(&before, &after).iter().all(|d| {
                slice
                    .recompute_contract
                    .allowed_symbols
                    .contains(&d.key.to_string())
            });
        let fixed = head_with(&root, &upstream, "repair", "src/lib.rs", &repair)?;
        let prepared = engine.prepare(&tx.tx_id, &fixed)?;
        let repaired_ok = prepared.state == TxState::Validated && respects_contract;
        if repaired_ok {
            engine.commit(
                &tx.tx_id,
                prepared.commit_token.as_deref().ok_or("missing token")?,
                "repair-commit",
            )?;
        }
        rows.push(json!({"id": case.id, "kind": "synthetic_api_skew", "expected_code": case.expected_code,
            "blocked_before_ref_update": blocked, "expected_error_observed": expected_error,
            "baseline_bytes": human_bytes, "baseline_raw_json_transport_bytes": transport_bytes,
            "baseline_rendered_diagnostic_bytes": rendered.len(), "slice_bytes": slice_json.len(),
            "reduction": 1.0-slice_json.len() as f64/human_bytes as f64,
            "raw_json_transport_reduction": 1.0-slice_json.len() as f64/transport_bytes as f64,
            "truncated": slice.recompute_contract.truncated, "deterministic_local_repair_passed": repaired_ok,
            "repair_respects_allowed_symbols": respects_contract}));
    }
    Ok(rows)
}

fn copy_sources(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(name.to_str(), Some("target" | ".git" | "benchmarks")) {
            continue;
        }
        let ty = entry.file_type()?;
        if ty.is_symlink() {
            return Err("source snapshot contains a symlink".into());
        }
        if ty.is_dir() {
            copy_sources(&entry.path(), &to.join(name))?;
        } else if ty.is_file() {
            fs::copy(entry.path(), to.join(name))?;
        }
    }
    Ok(())
}

fn validation(raw: &Path, workspace: &Path) -> Result<Value> {
    let root = raw.join("validation-workspace");
    copy_sources(workspace, &root)?;
    // Examples embed these manifests; preserve them in the snapshot too.
    fs::create_dir_all(root.join("benchmarks"))?;
    for name in ["api-skew.json", "stage1a.json", "real-stage1a.json"] {
        fs::copy(
            workspace.join("benchmarks").join(name),
            root.join("benchmarks").join(name),
        )?;
    }
    let path = "crates/mergetx-lang-rust/src/lib.rs";
    let original = fs::read_to_string(root.join(path))?;
    let mut rows = Vec::new();
    // Fresh target directories are not removed or shared between arms.
    for repeat in 0..3 {
        for mode in ["cold", "warm"] {
            let order = if repeat % 2 == 0 {
                ["incremental", "full"]
            } else {
                ["full", "incremental"]
            };
            for arm in order {
                let target = raw.join(format!("verify-{mode}-{repeat}-{arm}"));
                let target_str = target.to_str().ok_or("target path")?;
                fs::write(root.join(path), &original)?;
                if mode == "warm" {
                    let out = run(
                        "cargo",
                        &["check", "--workspace", "--all-targets", "--locked"],
                        &root,
                        &[("CARGO_TARGET_DIR", target_str)],
                        None,
                        &Limits::default(),
                    )?;
                    if !out.success {
                        return Err(format!(
                            "cache warmup failed: {}",
                            String::from_utf8_lossy(&out.stderr)
                        )
                        .into());
                    }
                }
                fs::write(
                    root.join(path),
                    format!(
                        "{original}\n#[allow(dead_code)]\nfn __gate1_verify_{repeat}_{mode}() {{}}\n"
                    ),
                )?;
                let started = Instant::now();
                let (passed, packages) = if arm == "incremental" {
                    let verified = verify(
                        &root,
                        &[path.into()],
                        false,
                        false,
                        &target,
                        &Limits::default(),
                    )?;
                    (verified.passed, verified.packages)
                } else {
                    let out = run(
                        "cargo",
                        &[
                            "check",
                            "--workspace",
                            "--all-targets",
                            "--locked",
                            "--message-format=json",
                        ],
                        &root,
                        &[("CARGO_TARGET_DIR", target_str)],
                        None,
                        &Limits::default(),
                    )?;
                    fs::write(
                        raw.join(format!("verify-{mode}-{repeat}-full.stdout.jsonl")),
                        &out.stdout,
                    )?;
                    fs::write(
                        raw.join(format!("verify-{mode}-{repeat}-full.stderr")),
                        &out.stderr,
                    )?;
                    (out.success, vec!["--workspace".into()])
                };
                rows.push(json!({"mode": mode, "repeat": repeat, "arm": arm, "passed": passed, "packages": packages,
                    "wall_ms": started.elapsed().as_secs_f64()*1000.0}));
                if !passed {
                    return Err(format!("validation comparison failed: {arm}/{mode}").into());
                }
            }
        }
    }
    let mut summaries = BTreeMap::new();
    for mode in ["cold", "warm"] {
        let inc = distribution(
            rows.iter()
                .filter(|r| r["mode"] == mode && r["arm"] == "incremental")
                .filter_map(|r| r["wall_ms"].as_f64())
                .collect(),
        );
        let full = distribution(
            rows.iter()
                .filter(|r| r["mode"] == mode && r["arm"] == "full")
                .filter_map(|r| r["wall_ms"].as_f64())
                .collect(),
        );
        summaries.insert(mode, json!({"incremental_ms": inc, "full_ms": full,
            "median_reduction": 1.0-inc["median"].as_f64().ok_or("missing median")?/full["median"].as_f64().ok_or("missing median")?}));
    }
    Ok(
        json!({"workspace": "mergetx actual six-package workspace snapshot", "change": "private nonopaque Rust declaration; body-only/API-unchanged validation path",
        "metadata_overhead_included": true, "cargo_cache": "fresh per cold arm; full-workspace warmup per warm arm; no deletion or shared target directories", "summaries": summaries, "rows": rows}),
    )
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() == 2 {
        let inputs: Inputs = serde_json::from_slice(&fs::read(&args[0])?)?;
        fs::write(
            &args[1],
            serde_json::to_string_pretty(&symbol_history(&inputs.history)?)?,
        )?;
        return Ok(());
    }
    if args.len() != 3 {
        return Err("usage: gate1 INPUTS_JSON RAW_DIR WORKSPACE".into());
    }
    let inputs: Inputs = serde_json::from_slice(&fs::read(&args[0])?)?;
    let raw = PathBuf::from(&args[1]);
    eprintln!("Measuring historical fallback distribution");
    let history = static_history(&inputs.history)?;
    let symbol_replay = symbol_history(&inputs.history)?;
    eprintln!("Measuring medium-repository increments");
    let medium = medium(&inputs.medium)?;
    fs::write(
        raw.join("static-measurements.json"),
        serde_json::to_string_pretty(
            &json!({"history": history, "historical_symbol_replay": symbol_replay, "medium_repository": medium}),
        )?,
    )?;
    eprintln!("Measuring actual transaction conflict slices");
    let mut slice_rows = real_slices(&inputs.history, &raw)?;
    let api_rows = api_slices(&raw)?;
    slice_rows.extend(api_rows.iter().cloned());
    let reductions = distribution(
        slice_rows
            .iter()
            .filter_map(|r| r["reduction"].as_f64())
            .collect(),
    );
    let real_reductions = distribution(
        slice_rows
            .iter()
            .filter(|r| {
                r["kind"] == "real_source_same_symbol_injection"
                    && r["included_in_distribution"] != false
            })
            .filter_map(|r| r["reduction"].as_f64())
            .collect(),
    );
    let api_reductions = distribution(
        slice_rows
            .iter()
            .filter(|r| r["kind"] == "synthetic_api_skew")
            .filter_map(|r| r["reduction"].as_f64())
            .collect(),
    );
    let within_budget = slice_rows
        .iter()
        .filter(|r| r["slice_bytes"].is_number())
        .all(|r| r["slice_bytes"].as_u64().is_some_and(|n| n <= 4096));
    // Save partial evidence before expensive cold-cache compiler comparisons.
    let mut report = json!({"schema_version": 2, "history": history, "historical_symbol_replay": symbol_replay, "medium_repository": medium,
        "api_skew": {"case_count": api_rows.len(), "blocked_count": api_rows.iter().filter(|r| r["blocked_before_ref_update"] == true && r["expected_error_observed"] == true).count(),
            "deterministic_local_repair_pass_count": api_rows.iter().filter(|r| r["deterministic_local_repair_passed"] == true).count()},
        "slices": {"baseline": "complete affected source files plus Git conflict-marked output and full rustc rendered diagnostics; raw Cargo JSON transport and stderr reported separately", "reduction": reductions,
            "by_workload": {"real_source_same_symbol": real_reductions, "api_skew": api_reductions},
            "all_within_4096_bytes": within_budget, "rows": slice_rows}, "gate_1_accepted": false});
    fs::write(
        raw.join("measurements.json"),
        serde_json::to_string_pretty(&report)?,
    )?;
    eprintln!("Comparing cold/warm incremental and full Cargo verification");
    report["validation_comparison"] = validation(&raw, Path::new(&args[2]))?;
    fs::write(
        raw.join("measurements.json"),
        serde_json::to_string_pretty(&report)?,
    )?;
    Ok(())
}
