mod git;
use git::{Git, Scratch, Tree};
use mergetx_core::*;
use mergetx_lang_rust::{AnalysisCache, analyze, diff_symbols};
use mergetx_verify::{
    ApiSkewEvidence, Sources, Verification, detect_api_skew_cached, process::Limits, verify,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::{File, OpenOptions},
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub limits: Limits,
    pub max_rebase_retries: u32,
    pub ttl_secs: u64,
    pub forbidden_paths: Vec<String>,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            limits: Limits::default(),
            max_rebase_retries: 2,
            ttl_secs: 900,
            forbidden_paths: Vec::new(),
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Transaction {
    pub tx_id: String,
    pub state: TxState,
    pub base_oid: String,
    pub target_ref: String,
    pub integration_oid: Option<String>,
    pub candidate_head_oid: Option<String>,
    pub merged_oid: Option<String>,
    pub commit_token: Option<String>,
    pub epoch: u64,
    pub retries: u32,
    pub revision: u64,
    pub updated_at: u64,
    pub expires_at: u64,
    pub verification: Option<Verification>,
    pub api_skew: Vec<ApiSkewEvidence>,
    pub deltas: Vec<SymbolDelta>,
    pub fallback_reasons: Vec<String>,
    pub failure: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Lease {
    pub tx_id: String,
    pub symbol: String,
    pub expires_at: u64,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct LeaseResult {
    pub registered: bool,
    pub overlaps: Vec<Lease>,
}

pub struct Engine {
    db: Connection,
    git: Git,
    analysis_cache: AnalysisCache,
    pub config: Config,
}

#[derive(Debug)]
struct OpLock(File);

impl OpLock {
    fn acquire(path: &Path) -> Result<Self> {
        // Keep the lock file in place so all contenders lock the same file.
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)?;
        match fs2::FileExt::try_lock_exclusive(&file) {
            Ok(()) => Ok(Self(file)),
            Err(error) if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
                Err("transaction operation is running in another process".into())
            }
            Err(error) => Err(error.into()),
        }
    }
}

impl Drop for OpLock {
    fn drop(&mut self) {
        // A concurrent fork can retain the open file description until exec.
        // Explicitly unlock so the lock is released when the operation ends.
        let _ = fs2::FileExt::unlock(&self.0);
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn check_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 128 || id.chars().any(|c| c.is_control()) {
        return Err("identifier must be 1..128 bytes without control characters".into());
    }
    Ok(())
}

impl Engine {
    fn operation_lock(&self, id: &str) -> Result<OpLock> {
        check_id(id)?;
        let name = hash_bytes(id)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        OpLock::acquire(&self.git.temp_root()?.join(format!("op_{name}.lock")))
    }
    pub fn open(root: &Path) -> Result<Self> {
        let config_path = root.join(".mergetx.json");
        let config: Config = if config_path.is_file() {
            serde_json::from_slice(&std::fs::read(config_path)?)?
        } else {
            Config::default()
        };
        if config.limits.timeout_secs == 0
            || config.limits.timeout_secs > 3600
            || config.limits.max_output_bytes < 1024
            || config.ttl_secs < config.limits.timeout_secs * 2
        {
            return Err("invalid process limits or transaction TTL".into());
        }
        for path in &config.forbidden_paths {
            validate_repo_path(path)?;
        }
        let git = Git::open(root, config.limits.clone())?;
        let state = git.temp_root()?;
        let db = Connection::open(state.join("ledger.sqlite3"))?;
        db.busy_timeout(Duration::from_secs(10))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "FULL")?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS transactions (id TEXT PRIMARY KEY, revision INTEGER NOT NULL, data TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS requests (id TEXT PRIMARY KEY, fingerprint TEXT NOT NULL, tx_id TEXT NOT NULL, result TEXT);
            CREATE TABLE IF NOT EXISTS leases (tx_id TEXT NOT NULL, symbol TEXT NOT NULL, expires INTEGER NOT NULL, PRIMARY KEY(tx_id,symbol));
            CREATE TABLE IF NOT EXISTS slices (tx_id TEXT PRIMARY KEY, data TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS epochs (id INTEGER PRIMARY KEY CHECK(id=1), value INTEGER NOT NULL);
            INSERT OR IGNORE INTO epochs VALUES(1,0);
            PRAGMA user_version = 1;")?;
        let mut engine = Self {
            db,
            git,
            config,
            analysis_cache: AnalysisCache::default(),
        };
        engine.reconcile()?;
        Ok(engine)
    }
    fn nonce(&self) -> Result<String> {
        Ok(self
            .db
            .query_row("SELECT lower(hex(randomblob(24)))", [], |r| r.get(0))?)
    }
    pub fn status(&self, id: &str) -> Result<Transaction> {
        let data: String = self
            .db
            .query_row("SELECT data FROM transactions WHERE id=?1", [id], |r| {
                r.get(0)
            })
            .optional()?
            .ok_or("unknown transaction")?;
        Ok(serde_json::from_str(&data)?)
    }
    fn store(&self, record: &mut Transaction) -> Result<()> {
        let revision = record.revision;
        record.revision += 1;
        record.updated_at = now();
        let count = self.db.execute(
            "UPDATE transactions SET data=?1, revision=?2 WHERE id=?3 AND revision=?4",
            params![
                serde_json::to_string(record)?,
                record.revision,
                record.tx_id,
                revision
            ],
        )?;
        if count != 1 {
            return Err("transaction modified concurrently; reload status".into());
        }
        if matches!(
            record.state,
            TxState::Committed | TxState::Aborted | TxState::Expired | TxState::Failed
        ) {
            self.db
                .execute("DELETE FROM leases WHERE tx_id=?1", [&record.tx_id])?;
        }
        Ok(())
    }
    fn fingerprint(operation: &str, args: &[&str]) -> Result<String> {
        Ok(serde_json::to_string(&(operation, args))?)
    }
    fn replay(&self, request: &str, fingerprint: &str) -> Result<Option<Transaction>> {
        check_id(request)?;
        let row: Option<(String, Option<String>)> = self
            .db
            .query_row(
                "SELECT fingerprint,result FROM requests WHERE id=?1",
                [request],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((stored, result)) = row {
            if stored != fingerprint {
                return Err("request_id already used with different arguments".into());
            }
            return result
                .map(|s| serde_json::from_str(&s).map_err(Into::into))
                .transpose()
                .and_then(|r| {
                    r.ok_or_else(|| {
                        "request in progress; query status or reconcile after timeout".into()
                    })
                    .map(Some)
                });
        }
        Ok(None)
    }
    pub fn begin(
        &mut self,
        target: &str,
        base: Option<&str>,
        request: &str,
    ) -> Result<Transaction> {
        let fp = Self::fingerprint("begin", &[target, base.unwrap_or("")])?;
        if let Some(result) = self.replay(request, &fp)? {
            return Ok(result);
        }
        self.git.target_safe(target)?;
        let target_oid = self.git.oid(target)?;
        let base = self.git.oid(base.unwrap_or(&target_oid))?;
        if !self
            .git
            .raw(
                &["merge-base", "--is-ancestor", &base, &target_oid],
                &[],
                None,
            )?
            .success
        {
            return Err("base is not an ancestor of target".into());
        }
        let id = format!("mtx_{}", self.nonce()?);
        let epoch = self
            .db
            .query_row("SELECT value FROM epochs WHERE id=1", [], |r| r.get(0))?;
        let record = Transaction {
            tx_id: id,
            state: TxState::Active,
            base_oid: base,
            target_ref: target.into(),
            integration_oid: None,
            candidate_head_oid: None,
            merged_oid: None,
            commit_token: None,
            epoch,
            retries: 0,
            revision: 0,
            updated_at: now(),
            expires_at: now() + self.config.ttl_secs,
            verification: None,
            api_skew: Vec::new(),
            deltas: Vec::new(),
            fallback_reasons: Vec::new(),
            failure: None,
        };
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // A concurrent caller may have reserved this id since replay was read.
        let existing: Option<(String, String)> = tx
            .query_row(
                "SELECT fingerprint,result FROM requests WHERE id=?1",
                [request],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((fingerprint, json)) = existing {
            if fingerprint != fp {
                return Err("request_id already used with different arguments".into());
            }
            return Ok(serde_json::from_str(&json)?);
        }
        let json = serde_json::to_string(&record)?;
        tx.execute(
            "INSERT INTO transactions VALUES(?1,0,?2)",
            params![record.tx_id, json],
        )?;
        tx.execute(
            "INSERT INTO requests VALUES(?1,?2,?3,?4)",
            params![request, fp, record.tx_id, json],
        )?;
        tx.commit()?;
        Ok(record)
    }
    pub fn lease(&mut self, id: &str, symbols: &[String]) -> Result<LeaseResult> {
        let _lock = self.operation_lock(id)?;
        let mut record = self.status(id)?;
        if !matches!(
            record.state,
            TxState::Active | TxState::Recomputing | TxState::ConflictDetected
        ) {
            return Err("leases require an active transaction".into());
        }
        if record.expires_at <= now() {
            return Err("transaction expired".into());
        }
        for symbol in symbols {
            check_id(symbol)?;
        }
        record.expires_at = now() + self.config.ttl_secs;
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM leases WHERE tx_id=?1 OR expires<=?2",
            params![id, now()],
        )?;
        let mut overlaps = Vec::new();
        for symbol in symbols {
            let mut stmt = tx.prepare("SELECT tx_id,symbol,expires FROM leases WHERE symbol=?1 AND tx_id<>?2 AND expires>?3")?;
            overlaps.extend(
                stmt.query_map(params![symbol, id, now()], |row| {
                    Ok(Lease {
                        tx_id: row.get(0)?,
                        symbol: row.get(1)?,
                        expires_at: row.get(2)?,
                    })
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?,
            );
            tx.execute(
                "INSERT INTO leases VALUES(?1,?2,?3)",
                params![id, symbol, record.expires_at],
            )?;
        }
        tx.commit()?;
        self.store(&mut record)?;
        Ok(LeaseResult {
            registered: true,
            overlaps,
        })
    }
    pub fn overlap(&self, symbols: &[String]) -> Result<Vec<Lease>> {
        let mut result = Vec::new();
        for symbol in symbols {
            let mut stmt = self.db.prepare(
                "SELECT tx_id,symbol,expires FROM leases WHERE symbol=?1 AND expires>?2",
            )?;
            result.extend(
                stmt.query_map(params![symbol, now()], |r| {
                    Ok(Lease {
                        tx_id: r.get(0)?,
                        symbol: r.get(1)?,
                        expires_at: r.get(2)?,
                    })
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?,
            );
        }
        Ok(result)
    }
    pub fn prepare(&mut self, id: &str, head: &str) -> Result<Transaction> {
        let _lock = self.operation_lock(id)?;
        self.prepare_unlocked(id, head)
    }
    fn prepare_unlocked(&mut self, id: &str, head: &str) -> Result<Transaction> {
        let mut record = self.status(id)?;
        if !matches!(
            record.state,
            TxState::Active
                | TxState::Validated
                | TxState::ConflictDetected
                | TxState::FallbackNeeded
                | TxState::Recomputing
                | TxState::CasRetry
        ) {
            return Err("transaction cannot prepare from current state".into());
        }
        if record.expires_at <= now() {
            record.state = TxState::Expired;
            self.store(&mut record)?;
            return Ok(record);
        }
        let head = self.git.oid(head)?;
        if !self
            .git
            .raw(
                &["merge-base", "--is-ancestor", &record.base_oid, &head],
                &[],
                None,
            )?
            .success
        {
            return Err("candidate head must descend from transaction base".into());
        }
        self.git.target_safe(&record.target_ref)?;
        record.integration_oid = Some(self.git.oid(&record.target_ref)?);
        record.candidate_head_oid = Some(head);
        record.state = TxState::Preparing;
        record.commit_token = None;
        record.merged_oid = None;
        record.verification = None;
        record.api_skew.clear();
        record.deltas.clear();
        record.fallback_reasons.clear();
        record.failure = None;
        self.store(&mut record)?;
        self.db.execute("DELETE FROM slices WHERE tx_id=?1", [id])?;
        if let Err(error) = self.prepare_inner(&mut record) {
            record.state = TxState::Failed;
            record.failure = Some(error.to_string());
            self.store(&mut record)?;
        }
        Ok(record)
    }
    fn prepare_inner(&mut self, record: &mut Transaction) -> Result<()> {
        let integration = record
            .integration_oid
            .clone()
            .ok_or("missing integration oid")?;
        if !self
            .git
            .raw(
                &[
                    "merge-base",
                    "--is-ancestor",
                    &record.base_oid,
                    &integration,
                ],
                &[],
                None,
            )?
            .success
        {
            return Err("integration was reset outside transaction ancestry".into());
        }
        let head = record
            .candidate_head_oid
            .clone()
            .ok_or("missing candidate head")?;
        let base_tree = self.git.tree(&record.base_oid)?;
        let ours_tree = self.git.tree(&integration)?;
        let theirs_tree = self.git.tree(&head)?;
        let base = self.sources(&base_tree)?;
        let ours = self.sources(&ours_tree)?;
        let theirs = self.sources(&theirs_tree)?;
        record.api_skew = detect_api_skew_cached(&mut self.analysis_cache, &base, &ours, &theirs);
        let scratch = Scratch::new(
            &self.git.temp_root()?,
            &format!("{}_{}", record.tx_id, self.nonce()?),
        )?;
        let mut merged = Tree::new();
        let paths: BTreeSet<_> = base_tree
            .keys()
            .chain(ours_tree.keys())
            .chain(theirs_tree.keys())
            .collect();
        let mut opaque = false;
        let mut api_changed = false;
        for path in paths {
            let b = base_tree.get(path);
            let o = ours_tree.get(path);
            let t = theirs_tree.get(path);
            let changed = b != o || b != t;
            if changed
                && self.config.forbidden_paths.iter().any(|prefix| {
                    path.eq_ignore_ascii_case(prefix)
                        || path
                            .to_lowercase()
                            .starts_with(&format!("{}/", prefix.to_lowercase()))
                })
            {
                return Err(format!("forbidden path: {path}").into());
            }
            if changed {
                if !path.ends_with(".rs") {
                    opaque = true;
                } else {
                    let bs = base.get(path).map_or("", String::as_str);
                    for side in [&ours, &theirs] {
                        let hs = side.get(path).map_or("", String::as_str);
                        let (ba, ha) = (
                            self.analysis_cache.analyze(path, bs)?,
                            self.analysis_cache.analyze(path, hs)?,
                        );
                        opaque |= !ba.opaque_reasons.is_empty() || !ha.opaque_reasons.is_empty();
                        let deltas = diff_symbols(&ba, &ha);
                        api_changed |= deltas.iter().any(|d| {
                            d.api_surface_changed
                                || ba
                                    .symbols
                                    .iter()
                                    .chain(&ha.symbols)
                                    .any(|s| s.key == d.key && s.visibility.is_exposed())
                        });
                        record.deltas.extend(deltas);
                    }
                }
            }
            let chosen = if o == t || t == b {
                o.cloned()
            } else if o == b {
                t.cloned()
            } else if let (Some(ob), Some(tb)) = (o, t) {
                if o.map(|b| &b.mode) != t.map(|b| &b.mode) {
                    record
                        .fallback_reasons
                        .push(format!("{path}:file_mode_conflict"));
                    record.state = TxState::FallbackNeeded;
                    self.store(record)?;
                    return Ok(());
                }
                let bs = b
                    .map(|blob| self.git.blob(blob))
                    .transpose()?
                    .unwrap_or_default();
                let os = self.git.blob(ob)?;
                let ts = self.git.blob(tb)?;
                if let [Ok(bs), Ok(os), Ok(ts)] = [bs, os, ts].map(String::from_utf8) {
                    match mergetx_merge::merge_cached(&mut self.analysis_cache, path, &bs, &os, &ts)
                    {
                        FileMergeOutcome::Merged { source, .. } => {
                            Some(self.git.store_blob(ob.mode.clone(), source.as_bytes())?)
                        }
                        FileMergeOutcome::Conflict { conflicts, .. } => {
                            self.save_conflict(
                                record,
                                ConflictClass::SameSymbolWriteWrite,
                                conflicts,
                                Vec::new(),
                            )?;
                            return Ok(());
                        }
                        FileMergeOutcome::OpaqueFallback { fallback_reason } => {
                            opaque = true;
                            record
                                .fallback_reasons
                                .push(format!("{path}:{fallback_reason}"));
                            // Native Git text merge is the explicit fallback. No
                            // conflict markers ever enter a committed tree.
                            let a = scratch.path.join("ours");
                            let bfile = scratch.path.join("base");
                            let c = scratch.path.join("theirs");
                            std::fs::write(&a, self.git.blob(ob)?)?;
                            std::fs::write(
                                &bfile,
                                if let Some(blob) = b {
                                    self.git.blob(blob)?
                                } else {
                                    Vec::new()
                                },
                            )?;
                            std::fs::write(&c, self.git.blob(tb)?)?;
                            let result = self.git.raw(
                                &[
                                    "merge-file",
                                    "-p",
                                    &git::tool_path(&a)?,
                                    &git::tool_path(&bfile)?,
                                    &git::tool_path(&c)?,
                                ],
                                &[],
                                None,
                            )?;
                            if !result.success {
                                record.state = TxState::FallbackNeeded;
                                self.store(record)?;
                                return Ok(());
                            }
                            Some(self.git.store_blob(ob.mode.clone(), &result.stdout)?)
                        }
                    }
                } else {
                    record
                        .fallback_reasons
                        .push(format!("{path}:binary_or_non_utf8_concurrent_edit"));
                    record.state = TxState::FallbackNeeded;
                    self.store(record)?;
                    return Ok(());
                }
            } else {
                let conflict = SymbolConflict {
                    symbol_key: path.clone(),
                    reason: "file_delete_modify".into(),
                    signature_before: None,
                    signature_after: None,
                    base_snippet: base.get(path).cloned(),
                    ours_snippet: ours.get(path).cloned(),
                    theirs_snippet: theirs.get(path).cloned(),
                    affected_callsites: Vec::new(),
                };
                self.save_conflict(
                    record,
                    ConflictClass::SameSymbolWriteWrite,
                    vec![conflict],
                    Vec::new(),
                )?;
                return Ok(());
            };
            if let Some(blob) = chosen {
                merged.insert(path.clone(), blob);
            }
        }
        let changed: Vec<_> = merged
            .keys()
            .chain(ours_tree.keys())
            .filter(|path| merged.get(*path) != ours_tree.get(*path))
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let candidate = scratch.path.join("candidate");
        self.git.materialize(&merged, &candidate)?;
        let tree_oid = self.git.write_tree(&merged, &scratch.path.join("index"))?;
        let verification = verify(
            &candidate,
            &changed,
            api_changed,
            opaque,
            &self.git.temp_root()?.join("cargo-target"),
            &self.config.limits,
        )?;
        record.verification = Some(verification.clone());
        if !verification.passed {
            let class = if record.api_skew.is_empty() {
                ConflictClass::CompileError
            } else {
                ConflictClass::CrossSymbolApiSkew
            };
            let mut conflicts = Vec::new();
            for evidence in &record.api_skew {
                let p = &evidence.symbol.file_path;
                let snippets = [&base, &ours, &theirs].map(|sources| {
                    let source = sources.get(p)?;
                    let parsed = analyze(p, source).ok()?;
                    parsed
                        .symbols
                        .iter()
                        .find(|s| s.key == evidence.symbol)
                        .map(|s| s.owned_span.text(source).to_owned())
                });
                conflicts.push(SymbolConflict {
                    symbol_key: evidence.symbol.to_string(),
                    reason: format!(
                        "API change overlaps approximate references in {}",
                        evidence.referencing_files.join(", ")
                    ),
                    signature_before: base
                        .get(p)
                        .and_then(|s| signature_for(p, s, &evidence.symbol)),
                    signature_after: [&ours, &theirs]
                        .iter()
                        .filter_map(|sources| sources.get(p))
                        .filter_map(|s| signature_for(p, s, &evidence.symbol))
                        .find(|signature| {
                            Some(signature)
                                != base
                                    .get(p)
                                    .and_then(|s| signature_for(p, s, &evidence.symbol))
                                    .as_ref()
                        }),
                    base_snippet: snippets[0].clone(),
                    ours_snippet: snippets[1].clone(),
                    theirs_snippet: snippets[2].clone(),
                    affected_callsites: verification
                        .diagnostics
                        .iter()
                        .filter_map(|d| {
                            let file = d.file.as_ref()?;
                            let line = d.line?;
                            let blob = merged.get(file)?;
                            let source = String::from_utf8(self.git.blob(blob).ok()?).ok()?;
                            let offset = source
                                .split_inclusive('\n')
                                .take(line.saturating_sub(1) as usize)
                                .map(str::len)
                                .sum::<usize>();
                            let parsed = analyze(file, &source).ok()?;
                            let enclosing = parsed
                                .symbols
                                .iter()
                                .filter(|s| {
                                    s.decl_span.start <= offset && s.decl_span.end >= offset
                                })
                                .min_by_key(|s| s.decl_span.end - s.decl_span.start);
                            Some(Callsite {
                                file: file.clone(),
                                line,
                                enclosing_symbol: enclosing.map(|s| s.key.to_string()),
                                snippet: enclosing.map_or_else(
                                    || {
                                        source
                                            .lines()
                                            .nth(line.saturating_sub(1) as usize)
                                            .unwrap_or("")
                                            .to_owned()
                                    },
                                    |s| s.owned_span.text(&source).to_owned(),
                                ),
                            })
                        })
                        .collect(),
                });
            }
            self.save_conflict(record, class, conflicts, verification.diagnostics)?;
            return Ok(());
        }
        self.git.assert_unchanged(&merged, &candidate)?;
        record.merged_oid =
            Some(
                self.git
                    .commit_object(&tree_oid, &integration, &head, &record.tx_id)?,
            );
        record.commit_token = Some(self.nonce()?);
        record.state = TxState::Validated;
        self.store(record)?;
        Ok(())
    }
    fn sources(&self, tree: &Tree) -> Result<Sources> {
        let mut sources = Sources::new();
        for (path, blob) in tree {
            if path.ends_with(".rs")
                && let Ok(source) = String::from_utf8(self.git.blob(blob)?)
            {
                sources.insert(path.clone(), source);
            }
        }
        Ok(sources)
    }
    fn save_conflict(
        &self,
        record: &mut Transaction,
        class: ConflictClass,
        conflicts: Vec<SymbolConflict>,
        diagnostics: Vec<Diagnostic>,
    ) -> Result<()> {
        let mut files: BTreeSet<_> = diagnostics.iter().filter_map(|d| d.file.clone()).collect();
        for evidence in &record.api_skew {
            files.extend(evidence.referencing_files.iter().cloned());
        }
        if files.is_empty() {
            for delta in &record.deltas {
                files.insert(delta.key.file_path.clone());
            }
        }
        let symbols: BTreeSet<_> = conflicts
            .iter()
            .flat_map(|c| {
                let callsite_symbols: Vec<_> = c
                    .affected_callsites
                    .iter()
                    .filter_map(|s| s.enclosing_symbol.clone())
                    .collect();
                if callsite_symbols.is_empty() {
                    vec![c.symbol_key.clone()]
                } else {
                    callsite_symbols
                }
            })
            .collect();
        let slice = ConflictSlice {
            schema_version: SCHEMA_VERSION,
            tx_id: record.tx_id.clone(),
            slice_token: self.nonce()?,
            target_ref: record.target_ref.clone(),
            base_oid: record.base_oid.clone(),
            integration_oid: record
                .integration_oid
                .clone()
                .ok_or("missing integration")?,
            conflict_class: class,
            conflicts,
            compiler_diagnostics: diagnostics,
            recompute_contract: RecomputeContract {
                allowed_files: files.into_iter().collect(),
                allowed_symbols: symbols.into_iter().collect(),
                must_rebase_on_integration_oid: record
                    .integration_oid
                    .clone()
                    .ok_or("missing integration")?,
                max_budget_bytes: DEFAULT_SLICE_BUDGET,
                truncated: false,
            },
        };
        let json = slice.bounded_json()?;
        record.state = TxState::ConflictDetected;
        let tx = self.db.unchecked_transaction()?;
        let revision = record.revision;
        record.revision += 1;
        record.updated_at = now();
        if tx.execute(
            "UPDATE transactions SET data=?1, revision=?2 WHERE id=?3 AND revision=?4",
            params![
                serde_json::to_string(record)?,
                record.revision,
                record.tx_id,
                revision
            ],
        )? != 1
        {
            return Err("concurrent conflict publication".into());
        }
        tx.execute(
            "INSERT OR REPLACE INTO slices VALUES(?1,?2)",
            params![record.tx_id, json],
        )?;
        tx.commit()?;
        Ok(())
    }
    pub fn slice(&mut self, id: &str) -> Result<String> {
        let _lock = self.operation_lock(id)?;
        let mut record = self.status(id)?;
        if !matches!(
            record.state,
            TxState::ConflictDetected | TxState::Recomputing
        ) {
            return Err("transaction has no active conflict slice".into());
        }
        let json = self
            .db
            .query_row("SELECT data FROM slices WHERE tx_id=?1", [id], |r| r.get(0))?;
        if record.state == TxState::ConflictDetected {
            record.state = TxState::Recomputing;
            self.store(&mut record)?;
        }
        Ok(json)
    }
    pub fn commit(&mut self, id: &str, token: &str, request: &str) -> Result<Transaction> {
        let _lock = self.operation_lock(id)?;
        let fp = Self::fingerprint("commit", &[id, token])?;
        if let Some(result) = self.replay(request, &fp)? {
            return Ok(result);
        }
        let mut record = self.status(id)?;
        if record.state != TxState::Validated || record.commit_token.as_deref() != Some(token) {
            return Err("validated transaction and matching commit_token required".into());
        }
        if record.expires_at <= now() {
            return Err("transaction expired; prepare a new transaction".into());
        }
        self.db.execute(
            "INSERT INTO requests VALUES(?1,?2,?3,NULL)",
            params![request, fp, id],
        )?;
        let result = self.commit_inner(&mut record);
        if let Err(error) = result {
            // Committing is intentionally retained for reconciliation if Git
            // may already have advanced; never pretend rollback of a ref.
            if record.state != TxState::Committing {
                record.failure = Some(error.to_string());
                self.store(&mut record)?;
            }
            return Err(error);
        }
        self.db.execute(
            "UPDATE requests SET result=?1 WHERE id=?2",
            params![serde_json::to_string(&record)?, request],
        )?;
        Ok(record)
    }
    fn commit_inner(&mut self, record: &mut Transaction) -> Result<()> {
        loop {
            self.git.target_safe(&record.target_ref)?;
            let expected = record
                .integration_oid
                .clone()
                .ok_or("missing integration")?;
            let merged = record.merged_oid.clone().ok_or("missing merged oid")?;
            record.state = TxState::Committing;
            self.store(record)?;
            let cas = self.git.raw(
                &[
                    "update-ref",
                    "--no-deref",
                    &record.target_ref,
                    &merged,
                    &expected,
                ],
                &[],
                None,
            )?;
            if cas.success {
                self.mark_committed(record)?;
                return Ok(());
            }
            if self.git.oid(&record.target_ref)? == expected {
                return Err(
                    format!("Git CAS failed: {}", String::from_utf8_lossy(&cas.stderr)).into(),
                );
            }
            record.retries += 1;
            record.state = TxState::CasRetry;
            record.commit_token = None;
            self.store(record)?;
            if record.retries > self.config.max_rebase_retries {
                self.save_conflict(record, ConflictClass::CasRetryLimit, Vec::new(), Vec::new())?;
                return Ok(());
            }
            let head = record
                .candidate_head_oid
                .clone()
                .ok_or("missing candidate")?;
            *record = self.prepare_unlocked(&record.tx_id, &head)?;
            if record.state != TxState::Validated {
                return Ok(());
            }
        }
    }
    fn mark_committed(&mut self, record: &mut Transaction) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("UPDATE epochs SET value=value+1 WHERE id=1", [])?;
        record.epoch = tx.query_row("SELECT value FROM epochs WHERE id=1", [], |r| r.get(0))?;
        record.state = TxState::Committed;
        record.commit_token = None;
        let revision = record.revision;
        record.revision += 1;
        record.updated_at = now();
        if tx.execute(
            "UPDATE transactions SET data=?1, revision=?2 WHERE id=?3 AND revision=?4",
            params![
                serde_json::to_string(record)?,
                record.revision,
                record.tx_id,
                revision
            ],
        )? != 1
        {
            return Err("concurrent finalization".into());
        }
        tx.execute("DELETE FROM leases WHERE tx_id=?1", [&record.tx_id])?;
        tx.commit()?;
        Ok(())
    }
    pub fn abort(&mut self, id: &str, request: &str) -> Result<Transaction> {
        let _lock = self.operation_lock(id)?;
        let fp = Self::fingerprint("abort", &[id])?;
        if let Some(record) = self.replay(request, &fp)? {
            return Ok(record);
        }
        let mut record = self.status(id)?;
        if matches!(
            record.state,
            TxState::Committed | TxState::Committing | TxState::Preparing
        ) {
            return Err("cannot abort committed or in-flight operation".into());
        }
        record.state = TxState::Aborted;
        record.commit_token = None;
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let rev = record.revision;
        record.revision += 1;
        record.updated_at = now();
        let json = serde_json::to_string(&record)?;
        if tx.execute(
            "UPDATE transactions SET revision=?1,data=?2 WHERE id=?3 AND revision=?4",
            params![record.revision, json, id, rev],
        )? != 1
        {
            return Err("concurrent transaction change".into());
        }
        tx.execute("DELETE FROM leases WHERE tx_id=?1", [id])?;
        tx.execute(
            "INSERT INTO requests VALUES(?1,?2,?3,?4)",
            params![request, fp, id, json],
        )?;
        tx.commit()?;
        Ok(record)
    }
    pub fn reconcile(&mut self) -> Result<Vec<String>> {
        let records: Vec<String> = self
            .db
            .prepare("SELECT data FROM transactions")?
            .query_map([], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        let mut repaired = Vec::new();
        for data in records {
            let mut record: Transaction = serde_json::from_str(&data)?;
            // A kernel file lock outlives slow compiles and disappears on a
            // crash, so elapsed time never steals a live operation.
            let Ok(_operation) = self.operation_lock(&record.tx_id) else {
                continue;
            };
            record = self.status(&record.tx_id)?;
            if record.state == TxState::Committing {
                let target = self.git.oid(&record.target_ref)?;
                let merged = record
                    .merged_oid
                    .as_deref()
                    .ok_or("incomplete committing record")?;
                if self
                    .git
                    .raw(&["merge-base", "--is-ancestor", merged, &target], &[], None)?
                    .success
                {
                    self.mark_committed(&mut record)?;
                } else {
                    record.state = TxState::Validated;
                    record.failure =
                        Some("recovered interrupted commit; use a new request_id".into());
                }
                if record.state != TxState::Committed {
                    self.store(&mut record)?;
                }
                self.db.execute(
                    "UPDATE requests SET result=?1 WHERE tx_id=?2 AND result IS NULL",
                    params![serde_json::to_string(&record)?, record.tx_id],
                )?;
                repaired.push(record.tx_id.clone());
            } else if record.state == TxState::Preparing {
                record.state = TxState::Failed;
                record.failure = Some("interrupted prepare; no ref was advanced".into());
                self.store(&mut record)?;
                repaired.push(record.tx_id.clone());
            } else if record.expires_at <= now()
                && !matches!(
                    record.state,
                    TxState::Committed
                        | TxState::Committing
                        | TxState::Preparing
                        | TxState::Aborted
                        | TxState::Expired
                        | TxState::Failed
                )
            {
                record.state = TxState::Expired;
                record.commit_token = None;
                self.store(&mut record)?;
                repaired.push(record.tx_id.clone());
            }
            if !matches!(record.state, TxState::Preparing | TxState::Committing) {
                let parent = self.git.temp_root()?.canonicalize()?;
                for entry in std::fs::read_dir(&parent)? {
                    let entry = entry?;
                    if entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(&format!("run_{}_", record.tx_id))
                        && entry.file_type()?.is_dir()
                        && !entry.file_type()?.is_symlink()
                    {
                        let resolved = entry.path().canonicalize()?;
                        if resolved.parent() == Some(parent.as_path()) {
                            std::fs::remove_dir_all(resolved)?;
                        }
                    }
                }
            }
            if matches!(
                record.state,
                TxState::Committed
                    | TxState::ConflictDetected
                    | TxState::FallbackNeeded
                    | TxState::Failed
                    | TxState::Validated
                    | TxState::CasRetry
            ) {
                self.db.execute(
                    "UPDATE requests SET result=?1 WHERE tx_id=?2 AND result IS NULL",
                    params![serde_json::to_string(&record)?, record.tx_id],
                )?;
            }
        }
        self.db
            .execute("DELETE FROM leases WHERE expires<=?1", [now()])?;
        Ok(repaired)
    }
}

fn signature_for(path: &str, source: &str, key: &SymbolKey) -> Option<String> {
    let parsed = analyze(path, source).ok()?;
    let record = parsed.symbols.iter().find(|s| &s.key == key)?;
    let declaration = record.decl_span.text(source);
    if matches!(
        key.kind,
        SymbolKind::Fn | SymbolKind::Method | SymbolKind::Impl | SymbolKind::ModDecl
    ) {
        Some(
            declaration
                .split('{')
                .next()
                .unwrap_or(declaration)
                .trim()
                .to_owned(),
        )
    } else {
        Some(declaration.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operation_lock_releases_with_a_live_duplicate() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "mergetx-test-op-{}-{unique}.lock",
            std::process::id()
        ));
        let lock = OpLock::acquire(&path).unwrap();
        // A forked Unix child shares the open file description in the same way.
        let duplicate = lock.0.try_clone().unwrap();
        assert_eq!(
            OpLock::acquire(&path).unwrap_err().to_string(),
            "transaction operation is running in another process"
        );
        drop(lock);

        assert!(path.is_file());
        let reacquired = OpLock::acquire(&path).map(drop);
        drop(duplicate);
        std::fs::remove_file(path).unwrap();
        reacquired.expect("operation lock should be released while the duplicate is still open");
    }
}
