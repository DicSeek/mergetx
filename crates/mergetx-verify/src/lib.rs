pub mod process;
use mergetx_core::*;
use mergetx_lang_rust::{AnalysisCache, diff_symbols};
use process::{Limits, run};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Verification {
    pub passed: bool,
    pub tier: u8,
    pub packages: Vec<String>,
    pub elapsed_ms: u128,
    pub diagnostics: Vec<Diagnostic>,
    pub workspace_widened: bool,
}

/// Metadata only supplies topology; the compiler decides semantic validity.
pub fn verify(
    root: &Path,
    changed: &[String],
    api_changed: bool,
    opaque: bool,
    target_dir: &Path,
    limits: &Limits,
) -> Result<Verification, String> {
    if !root.join("Cargo.toml").is_file() {
        return Err("no Cargo.toml; cannot certify a Rust integration".into());
    }
    if !root.join("Cargo.lock").is_file() {
        return Err("Cargo.lock must be committed before transaction validation".into());
    }
    let target = target_dir.to_str().ok_or("target directory is not UTF-8")?;
    // Resource-bounded verification stays deterministic when several isolated
    // candidate worktrees prepare concurrently on one host. Otherwise every
    // Tier 2 prepare can spawn parallel integration-test runners and time out
    // unrelated CAS participants through CPU contention.
    let envs = [
        ("CARGO_TARGET_DIR", target),
        ("CARGO_TERM_COLOR", "never"),
        ("CARGO_BUILD_JOBS", "1"),
        ("RUST_TEST_THREADS", "1"),
    ];
    let metadata = run(
        "cargo",
        &["metadata", "--format-version", "1", "--locked"],
        root,
        &envs,
        None,
        limits,
    )?;
    if !metadata.success {
        return Err(format!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&metadata.stderr)
        ));
    }
    let metadata_ms = metadata.elapsed_ms;
    let metadata: Value = serde_json::from_slice(&metadata.stdout).map_err(|e| e.to_string())?;
    let packages = metadata["packages"]
        .as_array()
        .ok_or("metadata missing packages")?;
    let canonical = root.canonicalize().map_err(|e| e.to_string())?;
    let mut affected = BTreeSet::new();
    let mut widen = opaque || changed.is_empty();
    for file in changed {
        let absolute = canonical.join(file);
        let owner = packages
            .iter()
            .filter_map(|p| {
                let manifest = p["manifest_path"].as_str()?;
                let dir = Path::new(manifest).parent()?.canonicalize().ok()?;
                absolute
                    .starts_with(&dir)
                    .then_some((dir.components().count(), p))
            })
            .max_by_key(|(depth, _)| *depth)
            .map(|(_, p)| p);
        if let Some(owner) = owner {
            affected.insert(
                owner["name"]
                    .as_str()
                    .ok_or("missing package name")?
                    .to_owned(),
            );
            if owner["targets"].as_array().is_some_and(|targets| {
                targets.iter().any(|t| {
                    t["kind"]
                        .as_array()
                        .is_some_and(|k| k.iter().any(|k| k == "proc-macro"))
                })
            }) {
                widen = true;
            }
        } else {
            widen = true;
        }
    }
    if api_changed {
        affected = reverse_workspace_closure(&metadata, &affected)?;
    }
    let mut args = vec![
        "check".to_owned(),
        "--all-targets".into(),
        "--message-format=json".into(),
    ];
    if widen {
        args.push("--workspace".into());
    } else {
        for name in &affected {
            args.extend(["-p".into(), name.clone()]);
        }
    }
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let mut args = args;
    args.push("--locked");
    let result = run("cargo", &args, root, &envs, None, limits)?;
    let mut diagnostics = Vec::new();
    let mut seen = BTreeSet::new();
    let mut build_finished = false;
    for line in result
        .stdout
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
    {
        let Ok(value) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if value["reason"] == "build-finished" {
            build_finished = value["success"] == true;
        }
        if value["reason"] != "compiler-message" || value["message"]["level"] != "error" {
            continue;
        }
        let message = &value["message"];
        let span = message["spans"]
            .as_array()
            .and_then(|s| s.iter().find(|s| s["is_primary"] == true));
        let diagnostic = Diagnostic {
            code: message["code"]["code"].as_str().map(str::to_owned),
            file: span
                .and_then(|s| s["file_name"].as_str())
                .map(|s| s.replace('\\', "/")),
            line: span.and_then(|s| s["line_start"].as_u64()),
            message: message["message"]
                .as_str()
                .unwrap_or("compiler error")
                .to_owned(),
        };
        if seen.insert(serde_json::to_string(&diagnostic).map_err(|e| e.to_string())?) {
            diagnostics.push(diagnostic);
        }
    }
    if !result.success && diagnostics.is_empty() {
        diagnostics.push(Diagnostic {
            code: None,
            file: None,
            line: None,
            message: String::from_utf8_lossy(&result.stderr)
                .chars()
                .take(2048)
                .collect(),
        });
    }
    let mut passed = result.success && build_finished && diagnostics.is_empty();
    let mut elapsed_ms = metadata_ms + result.elapsed_ms;
    if widen && passed {
        let tests = run(
            "cargo",
            &["test", "--workspace", "--all-targets", "--locked"],
            root,
            &envs,
            None,
            limits,
        )?;
        elapsed_ms += tests.elapsed_ms;
        passed = tests.success;
        if !tests.success {
            diagnostics.push(Diagnostic {
                code: None,
                file: None,
                line: None,
                message: format!(
                    "workspace tests failed: {}",
                    String::from_utf8_lossy(&tests.stderr)
                        .chars()
                        .rev()
                        .take(2048)
                        .collect::<String>()
                        .chars()
                        .rev()
                        .collect::<String>()
                ),
            });
        }
    }
    Ok(Verification {
        passed,
        tier: if widen { 2 } else { 1 },
        packages: if widen {
            packages
                .iter()
                .filter_map(|p| p["name"].as_str().map(str::to_owned))
                .collect()
        } else {
            affected.into_iter().collect()
        },
        elapsed_ms,
        diagnostics,
        workspace_widened: widen,
    })
}

fn reverse_workspace_closure(
    metadata: &Value,
    roots: &BTreeSet<String>,
) -> Result<BTreeSet<String>, String> {
    let packages = metadata["packages"]
        .as_array()
        .ok_or("metadata missing packages")?;
    let id_to_name: BTreeMap<_, _> = packages
        .iter()
        .filter_map(|p| Some((p["id"].as_str()?, p["name"].as_str()?)))
        .collect();
    let nodes = metadata["resolve"]["nodes"]
        .as_array()
        .ok_or("metadata missing resolved graph")?;
    let mut selected = roots.clone();
    loop {
        let previous = selected.len();
        for node in nodes {
            let Some(name) = node["id"].as_str().and_then(|id| id_to_name.get(id)) else {
                continue;
            };
            if node["dependencies"].as_array().is_some_and(|deps| {
                deps.iter()
                    .filter_map(Value::as_str)
                    .filter_map(|id| id_to_name.get(id))
                    .any(|dep| selected.contains(*dep))
            }) {
                selected.insert((*name).to_owned());
            }
        }
        if previous == selected.len() {
            return Ok(selected);
        }
    }
}

pub type Sources = BTreeMap<String, String>;
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiSkewEvidence {
    pub symbol: SymbolKey,
    pub referencing_files: Vec<String>,
    pub confidence: String,
}

/// Symmetric rw-antidependency prefilter. Never blocks on heuristic evidence
/// alone: failed compiler validation is the final semantic conflict oracle.
pub fn detect_api_skew(
    base: &Sources,
    integration: &Sources,
    candidate: &Sources,
) -> Vec<ApiSkewEvidence> {
    detect_api_skew_cached(&mut AnalysisCache::default(), base, integration, candidate)
}

pub fn detect_api_skew_cached(
    cache: &mut AnalysisCache,
    base: &Sources,
    integration: &Sources,
    candidate: &Sources,
) -> Vec<ApiSkewEvidence> {
    let mut evidence = Vec::new();
    for (writer, reader) in [(integration, candidate), (candidate, integration)] {
        let paths: BTreeSet<_> = base
            .keys()
            .chain(writer.keys())
            .filter(|p| p.ends_with(".rs"))
            .collect();
        for path in paths {
            let before = base.get(path).map_or("", String::as_str);
            let after = writer.get(path).map_or("", String::as_str);
            if before == after {
                continue;
            }
            let (Ok(b), Ok(h)) = (cache.analyze(path, before), cache.analyze(path, after)) else {
                continue;
            };
            for delta in diff_symbols(&b, &h)
                .into_iter()
                .filter(|d| d.api_surface_changed)
            {
                let referencing_files = reader
                    .iter()
                    .filter(|(p, s)| p.ends_with(".rs") && base.get(*p) != Some(*s))
                    .filter_map(|(p, s)| {
                        cache
                            .analyze(p, s)
                            .ok()
                            .filter(|a| a.references.iter().any(|r| r.name == delta.key.name))
                            .map(|_| p.clone())
                    })
                    .collect::<Vec<_>>();
                if !referencing_files.is_empty() {
                    evidence.push(ApiSkewEvidence {
                        symbol: delta.key,
                        referencing_files,
                        confidence: "approximate".into(),
                    });
                }
            }
        }
    }
    evidence
}
