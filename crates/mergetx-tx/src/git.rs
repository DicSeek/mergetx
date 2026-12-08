use mergetx_core::{hash_bytes, validate_repo_path};
use mergetx_verify::process::{Limits, Output, run};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blob {
    pub mode: String,
    pub oid: String,
}
pub type Tree = BTreeMap<String, Blob>;
pub struct Git {
    pub root: PathBuf,
    pub common: PathBuf,
    pub limits: Limits,
}
impl Git {
    pub fn open(root: &Path, limits: Limits) -> Result<Self, String> {
        let root = root.canonicalize().map_err(|e| e.to_string())?;
        let out = run(
            "git",
            &[
                "rev-parse",
                "--path-format=absolute",
                "--show-toplevel",
                "--git-common-dir",
            ],
            &root,
            &[],
            None,
            &limits,
        )?;
        if !out.success {
            return Err("not a non-bare Git repository".into());
        }
        let text = String::from_utf8(out.stdout).map_err(|e| e.to_string())?;
        let mut lines = text.lines();
        let root = PathBuf::from(lines.next().ok_or("missing repository root")?)
            .canonicalize()
            .map_err(|e| e.to_string())?;
        let common = PathBuf::from(lines.next().ok_or("missing common git dir")?)
            .canonicalize()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            root,
            common,
            limits,
        })
    }
    pub fn raw(
        &self,
        args: &[&str],
        envs: &[(&str, &str)],
        input: Option<&[u8]>,
    ) -> Result<Output, String> {
        run("git", args, &self.root, envs, input, &self.limits)
    }
    pub fn call(
        &self,
        args: &[&str],
        envs: &[(&str, &str)],
        input: Option<&[u8]>,
    ) -> Result<Vec<u8>, String> {
        let out = self.raw(args, envs, input)?;
        if !out.success {
            return Err(format!(
                "git {}: {}",
                args.first().unwrap_or(&""),
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        Ok(out.stdout)
    }
    pub fn string(&self, args: &[&str]) -> Result<String, String> {
        Ok(String::from_utf8(self.call(args, &[], None)?)
            .map_err(|e| e.to_string())?
            .trim()
            .to_owned())
    }
    pub fn oid(&self, revision: &str) -> Result<String, String> {
        self.string(&[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{revision}^{{commit}}"),
        ])
    }
    pub fn target_safe(&self, reference: &str) -> Result<(), String> {
        if !reference.starts_with("refs/heads/") {
            return Err("target must be a full refs/heads/... ref".into());
        }
        self.call(&["check-ref-format", reference], &[], None)?;
        if self
            .raw(&["symbolic-ref", "-q", reference], &[], None)?
            .success
        {
            return Err("symbolic target refs are forbidden".into());
        }
        let worktrees = self.call(&["worktree", "list", "--porcelain", "-z"], &[], None)?;
        for record in worktrees.split(|b| *b == 0) {
            if record.strip_prefix(b"branch ") == Some(reference.as_bytes()) {
                return Err("target branch is checked out in an active worktree".into());
            }
        }
        Ok(())
    }
    pub fn tree(&self, oid: &str) -> Result<Tree, String> {
        let listing = self.call(&["ls-tree", "-r", "-z", oid], &[], None)?;
        let mut tree = Tree::new();
        let mut folded_paths = std::collections::BTreeSet::new();
        for record in listing.split(|b| *b == 0).filter(|r| !r.is_empty()) {
            let tab = record
                .iter()
                .position(|b| *b == b'\t')
                .ok_or("malformed ls-tree")?;
            let info = std::str::from_utf8(&record[..tab])
                .map_err(|e| e.to_string())?
                .split_whitespace()
                .collect::<Vec<_>>();
            let path = std::str::from_utf8(&record[tab + 1..])
                .map_err(|_| "non-UTF-8 Git paths unsupported")?;
            validate_repo_path(path)?;
            if !folded_paths.insert(path.to_lowercase()) {
                return Err(format!("case-colliding repository path: {path}"));
            }
            if info.len() != 3 || !matches!(info[0], "100644" | "100755") || info[1] != "blob" {
                return Err(format!("unsupported symlink/submodule/tree mode at {path}"));
            }
            tree.insert(
                path.into(),
                Blob {
                    mode: info[0].into(),
                    oid: info[2].into(),
                },
            );
        }
        Ok(tree)
    }
    pub fn blob(&self, blob: &Blob) -> Result<Vec<u8>, String> {
        self.call(&["cat-file", "blob", &blob.oid], &[], None)
    }
    pub fn temp_root(&self) -> Result<PathBuf, String> {
        let root = self.common.join("mergetx");
        fs::create_dir_all(&root).map_err(|e| e.to_string())?;
        if fs::symlink_metadata(&root)
            .map_err(|e| e.to_string())?
            .file_type()
            .is_symlink()
            || !root
                .canonicalize()
                .map_err(|e| e.to_string())?
                .starts_with(&self.common)
        {
            return Err("unsafe mergetx state directory".into());
        }
        Ok(root)
    }
    pub fn materialize(&self, tree: &Tree, destination: &Path) -> Result<(), String> {
        fs::create_dir(destination).map_err(|e| e.to_string())?;
        for (path, blob) in tree {
            let target = destination.join(path);
            fs::create_dir_all(target.parent().ok_or("missing parent")?)
                .map_err(|e| e.to_string())?;
            fs::write(&target, self.blob(blob)?).map_err(|e| e.to_string())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(
                    target,
                    fs::Permissions::from_mode(if blob.mode == "100755" { 0o755 } else { 0o644 }),
                )
                .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }
    pub fn assert_unchanged(&self, tree: &Tree, root: &Path) -> Result<(), String> {
        for (path, blob) in tree {
            let file = root.join(path);
            if !file
                .canonicalize()
                .map_err(|e| e.to_string())?
                .starts_with(root.canonicalize().map_err(|e| e.to_string())?)
                || fs::symlink_metadata(&file)
                    .map_err(|e| e.to_string())?
                    .file_type()
                    .is_symlink()
            {
                return Err("validation changed file boundaries".into());
            }
            if hash_bytes(fs::read(file).map_err(|e| e.to_string())?)
                != hash_bytes(self.blob(blob)?)
            {
                return Err(format!("validation modified tracked source: {path}"));
            }
        }
        Ok(())
    }
    pub fn write_tree(&self, tree: &Tree, index: &Path) -> Result<String, String> {
        let index = tool_path(index)?;
        let envs = [("GIT_INDEX_FILE", index.as_str())];
        self.call(&["read-tree", "--empty"], &envs, None)?;
        let mut entries = Vec::new();
        for (path, blob) in tree {
            entries.extend_from_slice(format!("{} {}\t{}\0", blob.mode, blob.oid, path).as_bytes());
        }
        self.call(
            &["update-index", "-z", "--index-info"],
            &envs,
            Some(&entries),
        )?;
        Ok(String::from_utf8(self.call(&["write-tree"], &envs, None)?)
            .map_err(|e| e.to_string())?
            .trim()
            .into())
    }
    pub fn store_blob(&self, mode: String, bytes: &[u8]) -> Result<Blob, String> {
        Ok(Blob {
            mode,
            oid: String::from_utf8(self.call(
                &["hash-object", "-w", "--stdin"],
                &[],
                Some(bytes),
            )?)
            .map_err(|e| e.to_string())?
            .trim()
            .into(),
        })
    }
    pub fn commit_object(
        &self,
        tree: &str,
        integration: &str,
        head: &str,
        tx_id: &str,
    ) -> Result<String, String> {
        let mut args = vec!["commit-tree", tree, "-p", integration];
        if integration != head {
            args.extend(["-p", head]);
        }
        let envs = [
            ("GIT_AUTHOR_NAME", "mergetx"),
            ("GIT_AUTHOR_EMAIL", "mergetx@localhost"),
            ("GIT_COMMITTER_NAME", "mergetx"),
            ("GIT_COMMITTER_EMAIL", "mergetx@localhost"),
        ];
        Ok(String::from_utf8(self.call(
            &args,
            &envs,
            Some(format!("mergetx integration {tx_id}\n").as_bytes()),
        )?)
        .map_err(|e| e.to_string())?
        .trim()
        .into())
    }
}

pub fn tool_path(path: &Path) -> Result<String, String> {
    let path = path.to_str().ok_or("non-UTF-8 tool path")?;
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        return Ok(format!("//{}", unc.replace('\\', "/")));
    }
    Ok(path
        .strip_prefix(r"\\?\")
        .unwrap_or(path)
        .replace('\\', "/"))
}

pub struct Scratch {
    pub path: PathBuf,
    parent: PathBuf,
}
impl Scratch {
    pub fn new(parent: &Path, id: &str) -> Result<Self, String> {
        if id.chars().any(|c| !c.is_ascii_alphanumeric() && c != '_') {
            return Err("invalid scratch identifier".into());
        }
        let parent = parent.canonicalize().map_err(|e| e.to_string())?;
        let path = parent.join(format!("run_{id}"));
        fs::create_dir(&path).map_err(|e| e.to_string())?;
        Ok(Self { path, parent })
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        // Resolve and bound every recursive cleanup; never follow a substituted
        // directory link outside the dedicated state directory.
        if let Ok(path) = self.path.canonicalize()
            && path.parent() == Some(self.parent.as_path())
            && !fs::symlink_metadata(&self.path).is_ok_and(|m| m.file_type().is_symlink())
        {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}
