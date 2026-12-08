use mergetx_core::{FileMergeOutcome, hash_bytes};
use mergetx_lang_rust::analyze;
use mergetx_merge::merge;
use serde::Deserialize;
use std::{
    fs,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Deserialize)]
struct Corpus {
    cases: Vec<Case>,
}
#[derive(Deserialize)]
struct Case {
    id: String,
    path: String,
    base: String,
    ours: String,
    theirs: String,
    expected: String,
}

#[test]
fn frozen_40_case_corpus_and_cargo_oracle() {
    let corpus: Corpus = serde_json::from_str(
        include_str!("../../../benchmarks/stage1a.json").trim_start_matches('\u{feff}'),
    )
    .unwrap();
    assert_eq!(corpus.cases.len(), 40);
    let mut library = String::from("#![allow(dead_code, unused_imports)]\n");
    for (index, case) in corpus.cases.iter().enumerate() {
        let outcome = merge(&case.path, &case.base, &case.ours, &case.theirs);
        match (&*case.expected, outcome) {
            ("merged", FileMergeOutcome::Merged { source, .. }) => {
                let before = analyze(&case.path, &case.base).unwrap();
                let after = analyze(&case.path, &source).unwrap();
                for symbol in &before.symbols {
                    let bytes = symbol.owned_span.text(&case.base);
                    let unmodified_on_both = [&case.ours, &case.theirs].iter().all(|s| {
                        analyze(&case.path, s)
                            .unwrap()
                            .symbols
                            .iter()
                            .any(|r| r.key == symbol.key && r.owned_span.text(s) == bytes)
                    });
                    if unmodified_on_both {
                        assert!(after.symbols.iter().any(|r| r.key == symbol.key && r.owned_span.text(&source) == bytes), "fidelity: {}", case.id);
                    }
                }
                for marker in ["/// A", "/// B", "/// Ours", "/// Theirs", "#[inline]"] {
                    if case.ours.contains(marker) || case.theirs.contains(marker) {
                        assert_eq!(source.matches(marker).count(), 1, "{}: {marker}", case.id);
                    }
                }
                library.push_str(&format!("mod fixture_{index} {{\n{source}\n}}\n"));
            }
            ("conflict", FileMergeOutcome::Conflict { .. })
            | ("opaque_fallback", FileMergeOutcome::OpaqueFallback { .. }) => {}
            (expected, actual) => panic!("{} expected {expected}, got {actual:?}", case.id),
        }
    }
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("mergetx-oracle-{}-{unique}", std::process::id()));
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("Cargo.toml"), "[package]\nname = \"mergetx-oracle\"\nversion = \"0.0.0\"\nedition = \"2024\"\n[workspace]\n").unwrap();
    fs::write(root.join("src/lib.rs"), library).unwrap();
    // Only disposable fixtures are executed; analysis/merge never spawn processes.
    for args in [
        vec!["check", "--workspace", "--all-targets", "--offline"],
        vec!["test", "--workspace", "--offline"],
    ] {
        let result = Command::new("cargo")
            .args(args)
            .current_dir(&root)
            .env(
                "CARGO_TARGET_DIR",
                std::env::temp_dir().join("mergetx-oracle-target"),
            )
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    for file in ["src/lib.rs", "Cargo.toml", "Cargo.lock"] {
        fs::remove_file(root.join(file)).unwrap();
    }
    fs::remove_dir(root.join("src")).unwrap();
    fs::remove_dir(root).unwrap();
}

#[test]
fn bounded_malformed_input_sweep_never_panics_or_claims_invalid_success() {
    let source = "//! 文档\n#[derive(Debug)]\npub struct 数据 { pub field: u32 }\nimpl 数据 { fn a(&self) {} }\n";
    for offset in (0..source.len()).filter(|i| source.is_char_boundary(*i)) {
        let truncated = &source[..offset];
        if let FileMergeOutcome::Merged { source, .. } = merge("x.rs", source, truncated, source) {
            assert!(analyze("x.rs", &source).unwrap().syntax_valid);
        }
    }
}

#[test]
fn real_orch_runtime_40_pairs_preserve_every_original_symbol() {
    let Some(root) = std::env::var_os("MERGETX_ORCH_RUNTIME_PATH").map(std::path::PathBuf::from)
    else {
        eprintln!(
            "skipped: set MERGETX_ORCH_RUNTIME_PATH to the pinned read-only orchard checkout"
        );
        return;
    };
    let corpus: RealCorpus = serde_json::from_str(
        include_str!("../../../benchmarks/real-stage1a.json").trim_start_matches('\u{feff}'),
    )
    .unwrap();
    assert_eq!(corpus.files.len() * corpus.variants_per_file, 40);
    for file in corpus.files {
        let base = std::fs::read_to_string(root.join(&file.path)).unwrap();
        assert_eq!(
            hex(&hash_bytes(&base)),
            file.sha256,
            "pinned source changed: {}",
            file.path
        );
        for i in 0..corpus.variants_per_file {
            let ours = format!(
                "{base}\n/// Frozen oracle addition A {i}\nfn __mergetx_oracle_a_{i}() -> u8 {{ {i} }}\n"
            );
            let theirs = format!(
                "{base}\n/// Frozen oracle addition B {i}\nfn __mergetx_oracle_b_{i}() -> u8 {{ {} }}\n",
                i + 1
            );
            match merge(&file.path, &base, &ours, &theirs) {
                FileMergeOutcome::Merged { source, .. } => {
                    let before = analyze(&file.path, &base).unwrap();
                    let after = analyze(&file.path, &source).unwrap();
                    for symbol in before.symbols {
                        assert!(
                            after.symbols.iter().any(|s| s.key == symbol.key
                                && s.owned_span.text(&source) == symbol.owned_span.text(&base)),
                            "{}: {}",
                            file.path,
                            symbol.key
                        );
                    }
                    assert!(source.contains(&format!("/// Frozen oracle addition A {i}")));
                    assert!(source.contains(&format!("/// Frozen oracle addition B {i}")));
                }
                other => panic!("{} variant {i}: {other:?}", file.path),
            }
        }
    }
}

#[derive(Deserialize)]
struct RealCorpus {
    variants_per_file: usize,
    files: Vec<RealFile>,
}
#[derive(Deserialize)]
struct RealFile {
    path: String,
    sha256: String,
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
