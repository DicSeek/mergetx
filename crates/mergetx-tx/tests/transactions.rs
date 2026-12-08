use mergetx_core::TxState;
use mergetx_tx::Engine;
use serde::Deserialize;
use std::{
    fs,
    path::PathBuf,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

struct Repo {
    path: PathBuf,
}
impl Repo {
    fn new(library: &str, api: Option<&str>) -> Self {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("mergetx-tx-test-{}-{unique}", std::process::id()));
        fs::create_dir_all(path.join("src")).unwrap();
        fs::write(path.join("Cargo.toml"), "[package]\nname = \"tx-fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n[workspace]\n").unwrap();
        fs::write(path.join("src/lib.rs"), library).unwrap();
        fs::write(path.join("Cargo.lock"), "# Frozen dependency-free fixture\nversion = 4\n[[package]]\nname = \"tx-fixture\"\nversion = \"0.0.0\"\n").unwrap();
        if let Some(api) = api {
            fs::write(path.join("src/api.rs"), api).unwrap();
        }
        let repo = Self { path };
        repo.git(&["init", "-b", "main"]);
        repo.git(&["config", "user.name", "mergetx test"]);
        repo.git(&["config", "user.email", "test@localhost"]);
        repo.git(&["config", "core.autocrlf", "false"]);
        repo.git(&["add", "."]);
        repo.git(&["commit", "-m", "base"]);
        repo.git(&["branch", "integration"]);
        repo
    }
    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(&self.path)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }
    fn head_with(&self, base: &str, branch: &str, file: &str, contents: &str) -> String {
        self.git(&["checkout", "-B", branch, base]);
        fs::write(self.path.join(file), contents).unwrap();
        self.git(&["add", file]);
        self.git(&["commit", "-m", branch]);
        self.git(&["rev-parse", "HEAD"])
    }
}
impl Drop for Repo {
    fn drop(&mut self) {
        let temp = std::env::temp_dir().canonicalize().unwrap();
        if self.path.canonicalize().is_ok_and(|p| {
            p.starts_with(&temp)
                && p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("mergetx-tx-test-"))
        }) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

#[test]
fn independent_symbols_cas_rebase_idempotency_and_clean_worktree() {
    let base_source = "/// A\npub fn a() -> u8 { 0 }\n/// B\npub fn b() -> u8 { 0 }\n";
    let repo = Repo::new(base_source, None);
    let base = repo.git(&["rev-parse", "HEAD"]);
    let mut engine = Engine::open(&repo.path).unwrap();
    let a = engine
        .begin("refs/heads/integration", None, "begin-a")
        .unwrap();
    let b = engine
        .begin("refs/heads/integration", None, "begin-b")
        .unwrap();
    assert_eq!(
        engine
            .begin("refs/heads/integration", None, "begin-a")
            .unwrap()
            .tx_id,
        a.tx_id
    );
    assert!(engine.begin("refs/heads/main", None, "begin-a").is_err());
    let ah = repo.head_with(
        &base,
        "agent-a",
        "src/lib.rs",
        &base_source.replace("a() -> u8 { 0 }", "a() -> u8 { 1 }"),
    );
    let bh = repo.head_with(
        &base,
        "agent-b",
        "src/lib.rs",
        &base_source.replace("b() -> u8 { 0 }", "b() -> u8 { 2 }"),
    );
    let original_index = repo.git(&["write-tree"]);
    let pa = engine.prepare(&a.tx_id, &ah).unwrap();
    let pb = engine.prepare(&b.tx_id, &bh).unwrap();
    assert_eq!(pa.state, TxState::Validated, "{pa:?}");
    assert_eq!(pb.state, TxState::Validated, "{pb:?}");
    let committed_a = engine
        .commit(&a.tx_id, pa.commit_token.as_ref().unwrap(), "commit-a")
        .unwrap();
    assert_eq!(committed_a.state, TxState::Committed);
    // B was validated against the old integration. Its CAS must fail, remerge,
    // reverify and commit on the new integration without overwriting A.
    let committed_b = engine
        .commit(&b.tx_id, pb.commit_token.as_ref().unwrap(), "commit-b")
        .unwrap();
    assert_eq!(committed_b.state, TxState::Committed, "{committed_b:?}");
    assert_eq!(committed_b.retries, 1);
    assert_eq!(
        engine
            .commit(&b.tx_id, pb.commit_token.as_ref().unwrap(), "commit-b")
            .unwrap()
            .merged_oid,
        committed_b.merged_oid
    );
    let source = repo.git(&["show", "integration:src/lib.rs"]);
    assert!(source.contains("a() -> u8 { 1 }"));
    assert!(source.contains("b() -> u8 { 2 }"));
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), bh);
    assert_eq!(repo.git(&["write-tree"]), original_index);
    assert!(repo.git(&["status", "--porcelain"]).is_empty());
}

#[derive(Deserialize)]
struct Corpus {
    cases: Vec<SkewCase>,
}
#[derive(Deserialize)]
struct SkewCase {
    id: String,
    api_base: String,
    api_upstream: String,
    candidate_callsite: String,
    expected_code: String,
}

#[test]
fn all_15_frozen_api_skew_injections_are_blocked_before_ref_update() {
    let corpus: Corpus = serde_json::from_str(
        include_str!("../../../benchmarks/api-skew.json").trim_start_matches('\u{feff}'),
    )
    .unwrap();
    assert_eq!(corpus.cases.len(), 15);
    for case in corpus.cases {
        let repo = Repo::new("pub mod api;\n", Some(&case.api_base));
        let base = repo.git(&["rev-parse", "HEAD"]);
        let mut engine = Engine::open(&repo.path).unwrap();
        let transaction = engine
            .begin("refs/heads/integration", None, "begin")
            .unwrap();
        let upstream = repo.head_with(&base, "upstream", "src/api.rs", &case.api_upstream);
        repo.git(&["update-ref", "refs/heads/integration", &upstream, &base]);
        let head = repo.head_with(&base, "candidate", "src/lib.rs", &case.candidate_callsite);
        let result = engine.prepare(&transaction.tx_id, &head).unwrap();
        assert_eq!(
            result.state,
            TxState::ConflictDetected,
            "{}: {result:?}",
            case.id
        );
        let verification = result.verification.as_ref().unwrap();
        assert!(
            verification
                .diagnostics
                .iter()
                .any(|d| d.code.as_deref() == Some(&case.expected_code)),
            "{}: {verification:?}",
            case.id
        );
        let slice = engine.slice(&transaction.tx_id).unwrap();
        assert!(slice.len() <= 4096);
        let slice: mergetx_core::ConflictSlice = serde_json::from_str(&slice).unwrap();
        assert!(
            slice
                .compiler_diagnostics
                .iter()
                .any(|d| d.code.as_deref() == Some(&case.expected_code))
        );
        assert!(
            slice
                .conflicts
                .iter()
                .any(|c| c.signature_before.is_some() && c.signature_after.is_some())
        );
        assert!(
            slice.conflicts.iter().any(|c| {
                c.affected_callsites.iter().any(|s| {
                    s.file == "src/lib.rs"
                        && s.enclosing_symbol.as_deref() == Some("src/lib.rs::Fn:caller")
                        && s.snippet.contains("api::")
                })
            }),
            "{}: {slice:?}",
            case.id
        );
        assert!(
            slice
                .recompute_contract
                .allowed_files
                .contains(&"src/lib.rs".into())
        );
        assert!(
            slice
                .recompute_contract
                .allowed_symbols
                .iter()
                .any(|s| s.contains("caller"))
        );
        assert_eq!(slice.integration_oid, upstream);
        assert_eq!(repo.git(&["rev-parse", "integration"]), upstream);
        assert!(
            engine
                .commit(&transaction.tx_id, "invalid-token", "bad-commit")
                .is_err()
        );
    }
}

#[test]
fn leases_abort_and_checked_out_branch_guards() {
    let repo = Repo::new("fn a() {}", None);
    let mut engine = Engine::open(&repo.path).unwrap();
    assert!(
        engine
            .begin("refs/heads/main", None, "checked-out")
            .is_err()
    );
    let a = engine.begin("refs/heads/integration", None, "a").unwrap();
    let b = engine.begin("refs/heads/integration", None, "b").unwrap();
    let symbols = vec!["src/lib.rs::fn:a".into()];
    assert!(
        engine
            .lease(&a.tx_id, &symbols)
            .unwrap()
            .overlaps
            .is_empty()
    );
    assert_eq!(engine.lease(&b.tx_id, &symbols).unwrap().overlaps.len(), 1);
    assert_eq!(
        engine.abort(&a.tx_id, "abort-a").unwrap().state,
        TxState::Aborted
    );
    assert_eq!(
        engine.abort(&a.tx_id, "abort-a").unwrap().state,
        TxState::Aborted
    );
    assert_eq!(engine.overlap(&symbols).unwrap().len(), 1);
}

#[test]
fn interrupted_prepare_reconciles_and_cleans_only_owned_scratch() {
    let repo = Repo::new("fn a() {}", None);
    let mut engine = Engine::open(&repo.path).unwrap();
    let mut record = engine
        .begin("refs/heads/integration", None, "crash-begin")
        .unwrap();
    drop(engine);
    record.state = TxState::Preparing;
    let state = repo.path.join(".git/mergetx");
    let owned = state.join(format!("run_{}_orphan", record.tx_id));
    fs::create_dir(&owned).unwrap();
    fs::write(owned.join("source.rs"), "orphan").unwrap();
    let unrelated = state.join("unrelated");
    fs::create_dir(&unrelated).unwrap();
    let db = rusqlite::Connection::open(state.join("ledger.sqlite3")).unwrap();
    db.execute(
        "UPDATE transactions SET data=?1 WHERE id=?2",
        rusqlite::params![serde_json::to_string(&record).unwrap(), record.tx_id],
    )
    .unwrap();
    drop(db);
    let engine = Engine::open(&repo.path).unwrap();
    assert_eq!(engine.status(&record.tx_id).unwrap().state, TxState::Failed);
    assert!(!owned.exists());
    assert!(unrelated.exists());
}

#[test]
fn post_cas_crash_recovers_committed_state_and_request_replay() {
    let repo = Repo::new("pub fn a() -> u8 { 0 }", None);
    let base = repo.git(&["rev-parse", "HEAD"]);
    let head = repo.head_with(&base, "agent", "src/lib.rs", "pub fn a() -> u8 { 1 }");
    let mut engine = Engine::open(&repo.path).unwrap();
    let transaction = engine
        .begin("refs/heads/integration", None, "begin")
        .unwrap();
    let mut record = engine.prepare(&transaction.tx_id, &head).unwrap();
    assert_eq!(record.state, TxState::Validated, "{record:?}");
    let token = record.commit_token.clone().unwrap();
    record.state = TxState::Committing;
    drop(engine);
    let db = rusqlite::Connection::open(repo.path.join(".git/mergetx/ledger.sqlite3")).unwrap();
    db.execute(
        "UPDATE transactions SET data=?1 WHERE id=?2",
        rusqlite::params![serde_json::to_string(&record).unwrap(), record.tx_id],
    )
    .unwrap();
    let fingerprint =
        serde_json::to_string(&("commit", vec![record.tx_id.as_str(), token.as_str()])).unwrap();
    db.execute(
        "INSERT INTO requests VALUES('crashed',?1,?2,NULL)",
        rusqlite::params![fingerprint, record.tx_id],
    )
    .unwrap();
    repo.git(&[
        "update-ref",
        "refs/heads/integration",
        record.merged_oid.as_deref().unwrap(),
        &base,
    ]);
    drop(db);
    let mut engine = Engine::open(&repo.path).unwrap();
    assert_eq!(
        engine.status(&record.tx_id).unwrap().state,
        TxState::Committed
    );
    assert_eq!(
        engine
            .commit(&record.tx_id, &token, "crashed")
            .unwrap()
            .state,
        TxState::Committed
    );
}
