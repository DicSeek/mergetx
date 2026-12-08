//! Reproducible structural benchmark. Agent wall time/tokens require online runs.
use mergetx_core::{FileMergeOutcome, hash_bytes};
use mergetx_lang_rust::analyze;
use mergetx_verify::process::{Limits, run};
use serde::Deserialize;
use serde_json::json;
use std::{
    fs,
    path::PathBuf,
    time::{Instant, SystemTime, UNIX_EPOCH},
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
#[derive(Deserialize)]
struct RealManifest {
    provenance: Provenance,
    variants_per_file: usize,
    files: Vec<RealFile>,
}
#[derive(Deserialize)]
struct Provenance {
    local_head: String,
}
#[derive(Deserialize)]
struct RealFile {
    path: String,
    sha256: String,
}
struct Restore {
    root: PathBuf,
    files: Vec<(PathBuf, Vec<u8>)>,
}
struct TempDir {
    path: PathBuf,
    parent: PathBuf,
}
impl TempDir {
    fn new() -> std::io::Result<Self> {
        let parent = std::env::temp_dir().canonicalize()?;
        let path = parent.join(format!(
            "mergetx-benchmark-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(std::io::Error::other)?
                .as_nanos()
        ));
        fs::create_dir(&path)?;
        Ok(Self { path, parent })
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        if let Ok(path) = self.path.canonicalize()
            && path.parent() == Some(self.parent.as_path())
            && path
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("mergetx-benchmark-"))
            && !fs::symlink_metadata(&self.path).is_ok_and(|m| m.file_type().is_symlink())
        {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}
impl Restore {
    fn apply(&self) -> std::io::Result<()> {
        for (path, bytes) in &self.files {
            fs::write(self.root.join(path), bytes)?;
        }
        Ok(())
    }
}
impl Drop for Restore {
    fn drop(&mut self) {
        let _ = self.apply();
    }
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let output = args.next().map(PathBuf::from);
    let source_repo = args.next().map(PathBuf::from);
    let oracle_repo = args.next().map(PathBuf::from);
    if oracle_repo.is_some() && source_repo.is_none() {
        return Err("source checkout is required when running the real workspace oracle".into());
    }
    if let Some(root) = &oracle_repo
        && (!root.join(".git").exists()
            || fs::read_to_string(root.join(".mergetx-oracle-clone"))
                .ok()
                .as_deref()
                .map(str::trim)
                != Some("disposable"))
    {
        return Err("oracle writes require a disposable clone marked .mergetx-oracle-clone with contents disposable\\n".into());
    }
    let temp = TempDir::new()?;
    let mut rows = Vec::new();
    let mut durations = Vec::new();
    let mut false_conflicts = 0;
    let mut resolved = 0;
    let mut mismatches = 0;
    let mut all_cases: Vec<(&str, Case)> = Vec::new();
    let corpus: Corpus = serde_json::from_str(
        include_str!("../../../benchmarks/stage1a.json").trim_start_matches('\u{feff}'),
    )?;
    all_cases.extend(corpus.cases.into_iter().map(|case| ("synthetic", case)));
    let mut restore = None;
    if let Some(source) = &source_repo {
        let manifest: RealManifest = serde_json::from_str(
            include_str!("../../../benchmarks/real-stage1a.json").trim_start_matches('\u{feff}'),
        )?;
        let source_head = run(
            "git",
            &["rev-parse", "HEAD"],
            source,
            &[],
            None,
            &Limits::default(),
        )?;
        if !source_head.success
            || String::from_utf8_lossy(&source_head.stdout).trim() != manifest.provenance.local_head
        {
            return Err("source checkout is not at the pinned repository revision".into());
        }
        if let Some(root) = &oracle_repo {
            let clone_head = run(
                "git",
                &["rev-parse", "HEAD"],
                root,
                &[],
                None,
                &Limits::default(),
            )?;
            let clean = run(
                "git",
                &["status", "--porcelain"],
                root,
                &[],
                None,
                &Limits::default(),
            )?;
            if !clone_head.success
                || String::from_utf8_lossy(&clone_head.stdout).trim()
                    != manifest.provenance.local_head
                || !clean.success
                || !clean.stdout.is_empty()
            {
                return Err("oracle clone must be clean at the pinned source revision".into());
            }
        }
        let mut originals = Vec::new();
        for file in manifest.files {
            let base_bytes = fs::read(source.join(&file.path))?;
            if hex(&hash_bytes(&base_bytes)) != file.sha256 {
                return Err(format!("pinned source checksum changed: {}", file.path).into());
            }
            let base = String::from_utf8(base_bytes.clone())?;
            let original = if let Some(root) = &oracle_repo {
                let bytes = fs::read(root.join(&file.path))?;
                if bytes != base_bytes {
                    return Err(
                        format!("oracle clone differs from pinned source: {}", file.path).into(),
                    );
                }
                Some(bytes)
            } else {
                None
            };
            if let Some(original) = original {
                originals.push((PathBuf::from(&file.path), original));
            }
            for i in 0..manifest.variants_per_file {
                all_cases.push(("real_semi_synthetic", Case {
                    id: format!("{}-{i}", file.path.replace('/', "-").replace(".rs", "")), path: file.path.clone(), base: base.clone(),
                    ours: format!("{base}\n/// Frozen oracle addition A {i}\nfn __mergetx_oracle_a_{i}() -> u8 {{ {i} }}\n"),
                    theirs: format!("{base}\n/// Frozen oracle addition B {i}\nfn __mergetx_oracle_b_{i}() -> u8 {{ {} }}\n", i+1), expected: "merged".into(),
                }));
            }
        }
        if let Some(root) = &oracle_repo {
            restore = Some(Restore {
                root: root.clone(),
                files: originals,
            });
        }
    }
    for (name, case) in all_cases {
        let mut samples = Vec::new();
        let mut result = mergetx_merge::merge(&case.path, &case.base, &case.ours, &case.theirs);
        for _ in 0..3 {
            let started = Instant::now();
            result = mergetx_merge::merge(&case.path, &case.base, &case.ours, &case.theirs);
            samples.push(started.elapsed().as_secs_f64() * 1000.0);
        }
        samples.sort_by(f64::total_cmp);
        let median_ms = samples[1];
        durations.push(median_ms);
        let kind = match &result {
            FileMergeOutcome::Merged { .. } => "merged",
            FileMergeOutcome::Conflict { .. } => "conflict",
            FileMergeOutcome::OpaqueFallback { .. } => "opaque_fallback",
        };
        if kind != case.expected {
            mismatches += 1;
        }
        let mut fidelity = true;
        if let FileMergeOutcome::Merged { source, .. } = &result {
            let before = analyze(&case.path, &case.base)?;
            let after = analyze(&case.path, source)?;
            for symbol in before.symbols {
                let bytes = symbol.owned_span.text(&case.base);
                if [&case.ours, &case.theirs].iter().all(|src| {
                    analyze(&case.path, src).is_ok_and(|a| {
                        a.symbols
                            .iter()
                            .any(|s| s.key == symbol.key && s.owned_span.text(src) == bytes)
                    })
                }) {
                    fidelity &= after
                        .symbols
                        .iter()
                        .any(|s| s.key == symbol.key && s.owned_span.text(source) == bytes);
                }
            }
            if !fidelity {
                mismatches += 1;
            }
            if name == "real_semi_synthetic"
                && case.id.ends_with("-0")
                && let Some(root) = &oracle_repo
            {
                fs::write(root.join(&case.path), source)?;
            }
        }
        for (file, source) in [
            ("base", &case.base),
            ("ours", &case.ours),
            ("theirs", &case.theirs),
        ] {
            fs::write(temp.path.join(file), source)?;
        }
        let baseline = run(
            "git",
            &["merge-file", "-p", "ours", "base", "theirs"],
            &temp.path,
            &[],
            None,
            &Limits::default(),
        )?;
        if !baseline.success && case.expected == "merged" {
            false_conflicts += 1;
            if kind == "merged" {
                resolved += 1;
            }
        }
        rows.push(json!({"corpus": name, "id": case.id, "expected": case.expected, "actual": kind, "tier0_median_ms": median_ms, "unchanged_symbol_fidelity": fidelity, "git_text_merge_passed": baseline.success, "git_elapsed_ms": baseline.elapsed_ms}));
    }
    durations.sort_by(f64::total_cmp);
    let mut real_oracle = json!({"status": "not_run"});
    if let Some(root) = &oracle_repo {
        if !root.join(".git").is_dir() {
            return Err("oracle target must be an explicitly supplied disposable clone".into());
        }
        let mut checks = Vec::new();
        let cache = temp.path.join("cargo-target");
        let cache = cache.to_str().ok_or("cache path")?;
        for args in [
            vec!["check", "--workspace", "--all-targets", "--locked"],
            vec!["test", "--workspace", "--locked"],
        ] {
            let checked = run(
                "cargo",
                &args,
                root,
                &[("CARGO_TARGET_DIR", cache)],
                None,
                &Limits {
                    timeout_secs: 180,
                    max_output_bytes: 16 * 1024 * 1024,
                },
            )?;
            checks.push(json!({"command": args, "passed": checked.success, "elapsed_ms": checked.elapsed_ms, "stderr_tail": String::from_utf8_lossy(&checked.stderr).chars().rev().take(3000).collect::<String>().chars().rev().collect::<String>()}));
            if !checked.success {
                mismatches += 1;
            }
        }
        real_oracle = json!({"status": "executed", "checks": checks});
    }
    if let Some(restore) = &restore {
        restore.apply()?;
    }
    if let Some(root) = &oracle_repo {
        let clean = run(
            "git",
            &["status", "--porcelain"],
            root,
            &[],
            None,
            &Limits::default(),
        )?;
        if !clean.success || !clean.stdout.is_empty() {
            return Err("disposable oracle clone did not return to a clean state".into());
        }
    }
    let report = json!({
        "schema_version": 1, "case_count": rows.len(), "mismatches": mismatches,
        "git_false_conflict_count": false_conflicts, "structured_resolved_count": resolved,
        "false_conflict_resolution_rate": if false_conflicts > 0 { Some(resolved as f64 / false_conflicts as f64) } else { None },
        "tier0_per_file_median_ms": durations[durations.len()/2],
        "real_repository_oracle": real_oracle,
        "real_corpus_cases": if source_repo.is_some() { 40 } else { 0 },
        "real_corpus_source_bytes_bundled": false,
        "unmeasured": ["100–500 file incremental latency", "online agent serial baseline A", "agent token cost", "slice compression median against raw diagnostics", "Gate 1 real task distribution fallback rate"],
        "gate_1_accepted": false,
        "rows": rows,
    });
    let json = serde_json::to_string_pretty(&report)?;
    if let Some(path) = output {
        fs::write(path, &json)?;
    } else {
        println!("{json}");
    }
    if mismatches > 0 {
        return Err(format!("{mismatches} oracle mismatch(es)").into());
    }
    Ok(())
}
