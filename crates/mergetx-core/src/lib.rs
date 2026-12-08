//! Stable, serializable contracts. This crate never executes repository code.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fmt, path::Path};

pub const SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_SLICE_BUDGET: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByteSpan {
    pub start: usize,
    pub end: usize,
}
impl ByteSpan {
    pub fn text<'a>(&self, source: &'a str) -> &'a str {
        &source[self.start..self.end]
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LanguageId {
    Rust,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolKind {
    Fn,
    Method,
    Struct,
    Enum,
    Trait,
    Impl,
    TypeAlias,
    Const,
    Static,
    ModDecl,
    UseGroup,
    MacroDef,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SymbolKey {
    pub file_path: String,
    pub language: LanguageId,
    pub container_path: Vec<String>,
    pub kind: SymbolKind,
    pub name: String,
    pub disambiguator: Option<String>,
}
impl fmt::Display for SymbolKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}::", self.file_path)?;
        for scope in &self.container_path {
            write!(f, "{scope}::")?;
        }
        write!(f, "{:?}:{}", self.kind, self.name)?;
        if let Some(id) = &self.disambiguator {
            write!(f, "#{id}")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    Public,
    PubCrate,
    Restricted(String),
    Private,
}
impl Visibility {
    pub fn is_exposed(&self) -> bool {
        !matches!(self, Self::Private)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SymbolRecord {
    pub key: SymbolKey,
    pub owned_span: ByteSpan,
    pub decl_span: ByteSpan,
    pub visibility: Visibility,
    pub signature_hash: [u8; 32],
    pub body_hash: [u8; 32],
    pub has_opaque_syntax: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "confidence", rename_all = "snake_case")]
pub enum RefConfidence {
    Exact {
        target: SymbolKey,
    },
    Approximate {
        candidates: Vec<SymbolKey>,
        rationale: String,
    },
    Opaque {
        reason: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reference {
    pub name: String,
    pub span: ByteSpan,
    pub evidence: RefConfidence,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeltaKind {
    Added,
    Deleted,
    BodyChanged,
    SignatureChanged,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SymbolDelta {
    pub key: SymbolKey,
    pub kind: DeltaKind,
    pub api_surface_changed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictClass {
    SameSymbolWriteWrite,
    CrossSymbolApiSkew,
    CompileError,
    CasRetryLimit,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SymbolConflict {
    pub symbol_key: String,
    pub reason: String,
    #[serde(default)]
    pub signature_before: Option<String>,
    #[serde(default)]
    pub signature_after: Option<String>,
    pub base_snippet: Option<String>,
    pub ours_snippet: Option<String>,
    pub theirs_snippet: Option<String>,
    #[serde(default)]
    pub affected_callsites: Vec<Callsite>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Callsite {
    pub file: String,
    pub line: u64,
    pub enclosing_symbol: Option<String>,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum FileMergeOutcome {
    Merged {
        source: String,
        api_surface_changed: bool,
    },
    Conflict {
        conflict_class: ConflictClass,
        conflicts: Vec<SymbolConflict>,
    },
    OpaqueFallback {
        fallback_reason: String,
    },
}

/// No canonicalization or subprocesses: validate the protocol path lexically.
pub fn validate_repo_path(path: &str) -> Result<String, String> {
    let path = path.replace('\\', "/");
    if path.is_empty()
        || Path::new(&path).is_absolute()
        || path.contains(':')
        || path.contains('\0')
    {
        return Err("expected a repository-relative path without ADS".into());
    }
    if path.split('/').any(|p| {
        p.is_empty()
            || p == "."
            || p == ".."
            || p.eq_ignore_ascii_case(".git")
            || p.ends_with(['.', ' '])
            || p.chars()
                .any(|c| c.is_control() || matches!(c, '<' | '>' | '"' | '|' | '?' | '*'))
            || is_windows_device(p)
    }) {
        return Err("unsafe path component".into());
    }
    Ok(path)
}

fn is_windows_device(component: &str) -> bool {
    let stem = component
        .split('.')
        .next()
        .unwrap_or(component)
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|s| {
            matches!(
                s,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}

pub fn hash_bytes(bytes: impl AsRef<[u8]>) -> [u8; 32] {
    Sha256::digest(bytes.as_ref()).into()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TxState {
    Active,
    Preparing,
    Validated,
    ConflictDetected,
    FallbackNeeded,
    Recomputing,
    Committing,
    Committed,
    CasRetry,
    Aborted,
    Expired,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Diagnostic {
    pub code: Option<String>,
    pub file: Option<String>,
    pub line: Option<u64>,
    pub message: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecomputeContract {
    pub allowed_files: Vec<String>,
    pub allowed_symbols: Vec<String>,
    pub must_rebase_on_integration_oid: String,
    pub max_budget_bytes: usize,
    pub truncated: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictSlice {
    pub schema_version: u32,
    pub tx_id: String,
    pub slice_token: String,
    pub target_ref: String,
    pub base_oid: String,
    pub integration_oid: String,
    pub conflict_class: ConflictClass,
    pub conflicts: Vec<SymbolConflict>,
    pub compiler_diagnostics: Vec<Diagnostic>,
    pub recompute_contract: RecomputeContract,
}

/// Budget includes JSON escaping and all metadata, not just source snippets.
impl ConflictSlice {
    pub fn bounded_json(mut self) -> Result<String, String> {
        let budget = self.recompute_contract.max_budget_bytes;
        if budget < 1024 {
            return Err("slice budget must be at least 1024 bytes".into());
        }
        loop {
            let json = serde_json::to_string(&self).map_err(|e| e.to_string())?;
            if json.len() <= budget {
                return Ok(json);
            }
            self.recompute_contract.truncated = true;
            let mut snippets: Vec<_> = self
                .conflicts
                .iter_mut()
                .flat_map(|c| {
                    [
                        &mut c.base_snippet,
                        &mut c.ours_snippet,
                        &mut c.theirs_snippet,
                    ]
                })
                .filter_map(Option::as_mut)
                .collect();
            if let Some(s) = snippets
                .iter_mut()
                .filter(|s| s.len() > 64)
                .max_by_key(|s| s.len())
            {
                let mut boundary = s.len() / 2;
                while !s.is_char_boundary(boundary) {
                    boundary -= 1;
                }
                s.truncate(boundary);
                s.push('…');
                continue;
            }
            if let Some(site) = self
                .conflicts
                .iter_mut()
                .flat_map(|c| c.affected_callsites.iter_mut())
                .find(|site| site.snippet.len() > 128)
            {
                let mut boundary = site.snippet.len() / 2;
                while !site.snippet.is_char_boundary(boundary) {
                    boundary -= 1;
                }
                site.snippet.truncate(boundary);
                site.snippet.push('…');
                continue;
            }
            if let Some(c) = self
                .conflicts
                .iter_mut()
                .find(|c| c.affected_callsites.len() > 1)
            {
                c.affected_callsites.pop();
                continue;
            }
            if self.conflicts.len() > 1 {
                self.conflicts.pop();
                continue;
            }
            if self.compiler_diagnostics.len() > 1 {
                self.compiler_diagnostics.pop();
                continue;
            }
            if let Some(d) = self
                .compiler_diagnostics
                .first_mut()
                .filter(|d| d.message.len() > 128)
            {
                let mut boundary = d.message.len() / 2;
                while !d.message.is_char_boundary(boundary) {
                    boundary -= 1;
                }
                d.message.truncate(boundary);
                continue;
            }
            if let Some(signature) = self
                .conflicts
                .iter_mut()
                .flat_map(|c| [&mut c.signature_before, &mut c.signature_after])
                .filter_map(Option::as_mut)
                .filter(|s| s.len() > 128)
                .max_by_key(|s| s.len())
            {
                let mut boundary = signature.len() / 2;
                while !signature.is_char_boundary(boundary) {
                    boundary -= 1;
                }
                signature.truncate(boundary);
                signature.push('…');
                continue;
            }
            if let Some(reason) = self
                .conflicts
                .iter_mut()
                .map(|c| &mut c.reason)
                .find(|s| s.len() > 256)
            {
                let mut boundary = 256;
                while !reason.is_char_boundary(boundary) {
                    boundary -= 1;
                }
                reason.truncate(boundary);
                reason.push('…');
                continue;
            }
            // Keep repair permission lists complete; if metadata alone does not
            // fit, fail explicitly instead of returning an over-budget packet.
            return Err("slice metadata exceeds budget; request a larger explicit budget".into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn path_boundaries() {
        for path in [
            "../foo",
            "/src/a.rs",
            "C:\\a.rs",
            "src/a:ads",
            ".git/config",
            "src/../x",
            "src//a",
            "src/.GiT/x",
            "src/a.",
            "src/CON.rs",
            "src/NUL",
            "src/COM1.log",
            "src/file\nname.rs",
        ] {
            assert!(validate_repo_path(path).is_err(), "{path}");
        }
        assert_eq!(validate_repo_path("src\\lib.rs").unwrap(), "src/lib.rs");
    }

    #[test]
    fn escaped_utf8_conflict_packet_is_bounded_after_serialization() {
        let long = "中文\n\"\\".repeat(12000);
        let slice = ConflictSlice {
            schema_version: 1,
            tx_id: "mtx_test".into(),
            slice_token: "bound-to-oid".into(),
            target_ref: "refs/heads/integration".into(),
            base_oid: "a".repeat(40),
            integration_oid: "b".repeat(40),
            conflict_class: ConflictClass::SameSymbolWriteWrite,
            conflicts: vec![SymbolConflict {
                symbol_key: "src/lib.rs::fn:a".into(),
                reason: "same symbol".into(),
                signature_before: Some("fn a()".into()),
                signature_after: Some("fn a(x: u8)".into()),
                base_snippet: Some(long.clone()),
                ours_snippet: Some(long.clone()),
                theirs_snippet: Some(long.clone()),
                affected_callsites: vec![Callsite {
                    file: "src/lib.rs".into(),
                    line: 1,
                    enclosing_symbol: None,
                    snippet: long,
                }],
            }],
            compiler_diagnostics: vec![],
            recompute_contract: RecomputeContract {
                allowed_files: vec!["src/lib.rs".into()],
                allowed_symbols: vec!["src/lib.rs::fn:a".into()],
                must_rebase_on_integration_oid: "b".repeat(40),
                max_budget_bytes: 4096,
                truncated: false,
            },
        };
        let json = slice.bounded_json().unwrap();
        assert!(json.len() <= 4096);
        let parsed: ConflictSlice = serde_json::from_str(&json).unwrap();
        assert!(parsed.recompute_contract.truncated);
        assert_eq!(parsed.recompute_contract.allowed_files, vec!["src/lib.rs"]);
    }
}
