use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
};
use tempfile::TempDir;

struct Server {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
}

impl Server {
    fn start(repo: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_mergetx"))
            .args(["serve", "--repo"])
            .arg(repo)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        Self {
            stdin: child.stdin.take().unwrap(),
            stdout: BufReader::new(child.stdout.take().unwrap()),
            child,
        }
    }

    fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
        let line = json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params});
        writeln!(self.stdin, "{line}").unwrap();
        self.stdin.flush().unwrap();
        let mut response = String::new();
        self.stdout.read_line(&mut response).unwrap();
        serde_json::from_str(&response).unwrap()
    }

    fn notify(&mut self, method: &str, params: Value) {
        let line = json!({"jsonrpc":"2.0", "method":method, "params":params});
        writeln!(self.stdin, "{line}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn call_tool(&mut self, id: u64, name: &str, args: Value) -> Value {
        self.request(id, "tools/call", json!({"name":name, "arguments":args}))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn fixture() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname=\"mcp-fixture\"\nversion=\"0.0.0\"\nedition=\"2024\"\n[workspace]\n",
    )
    .unwrap();
    fs::write(dir.path().join("src/lib.rs"), "pub fn base() {}\n").unwrap();
    fs::write(
        dir.path().join("Cargo.lock"),
        "version = 4\n[[package]]\nname = \"mcp-fixture\"\nversion = \"0.0.0\"\n",
    )
    .unwrap();
    for args in [
        vec!["init", "-b", "main"],
        vec!["config", "user.name", "mergetx mcp test"],
        vec!["config", "user.email", "mcp@localhost"],
        vec!["add", "."],
        vec!["commit", "-m", "base"],
        vec!["branch", "integration"],
    ] {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    dir
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
fn stdio_handshake_exposes_exactly_seven_tools_and_runs_idempotent_transactions() {
    let repo = fixture();
    let mut server = Server::start(repo.path());
    let initialized = server.request(
        1,
        "initialize",
        json!({
            "protocolVersion":"2025-03-26",
            "capabilities":{},
            "clientInfo":{"name":"mergetx-test","version":"0.1"}
        }),
    );
    assert_eq!(initialized["id"], 1);
    assert!(initialized["result"]["protocolVersion"].is_string());
    server.notify("notifications/initialized", json!({}));

    let listed = server.request(2, "tools/list", json!({}));
    let mut names: Vec<_> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "tx_abort",
            "tx_begin",
            "tx_commit",
            "tx_conflict_slice",
            "tx_lease",
            "tx_prepare",
            "tx_status"
        ]
    );

    let begin = server.call_tool(
        3,
        "tx_begin",
        json!({"target_ref":"refs/heads/integration", "request_id":"mcp-begin"}),
    );
    assert_eq!(begin["id"], 3);
    let result = &begin["result"]["structuredContent"];
    let tx_id = result["tx_id"]
        .as_str()
        .expect("structured tx_begin result");
    assert_eq!(result["state"], "active");

    let replay = server.call_tool(
        4,
        "tx_begin",
        json!({"target_ref":"refs/heads/integration", "request_id":"mcp-begin"}),
    );
    assert_eq!(replay["result"]["structuredContent"]["tx_id"], tx_id);

    let lease = server.call_tool(
        5,
        "tx_lease",
        json!({"tx_id":tx_id, "symbols":["src/lib.rs::Fn:base"]}),
    );
    assert_eq!(lease["result"]["structuredContent"]["registered"], true);
    let status = server.call_tool(6, "tx_status", json!({"tx_id":tx_id}));
    assert_eq!(status["result"]["structuredContent"]["tx_id"], tx_id);
    let abort = server.call_tool(
        7,
        "tx_abort",
        json!({"tx_id":tx_id, "request_id":"mcp-abort"}),
    );
    assert_eq!(abort["result"]["structuredContent"]["state"], "aborted");
}

#[test]
fn stdio_prepare_commit_and_conflict_slice_follow_the_transaction_contract() {
    let repo = fixture();
    let base = git(repo.path(), &["rev-parse", "refs/heads/integration"]);
    let mut server = Server::start(repo.path());
    server.request(
        1,
        "initialize",
        json!({
            "protocolVersion":"2025-03-26", "capabilities":{},
            "clientInfo":{"name":"mergetx-test","version":"0.1"}
        }),
    );
    server.notify("notifications/initialized", json!({}));

    let begin = server.call_tool(
        2,
        "tx_begin",
        json!({
            "target_ref":"refs/heads/integration", "base_oid":base, "request_id":"commit-begin"
        }),
    );
    let tx_id = begin["result"]["structuredContent"]["tx_id"]
        .as_str()
        .unwrap()
        .to_owned();
    git(repo.path(), &["checkout", "-B", "candidate", &base]);
    fs::write(
        repo.path().join("src/lib.rs"),
        "pub fn base() {}\npub fn added() {}\n",
    )
    .unwrap();
    git(repo.path(), &["add", "src/lib.rs"]);
    git(repo.path(), &["commit", "-m", "candidate addition"]);
    let candidate = git(repo.path(), &["rev-parse", "HEAD"]);
    let prepared = server.call_tool(3, "tx_prepare", json!({"tx_id":tx_id,"head_oid":candidate}));
    assert_eq!(
        prepared["result"]["structuredContent"]["state"],
        "validated"
    );
    let token = prepared["result"]["structuredContent"]["commit_token"]
        .as_str()
        .unwrap();
    let committed = server.call_tool(
        4,
        "tx_commit",
        json!({
            "tx_id":tx_id, "commit_token":token, "request_id":"commit-final"
        }),
    );
    assert_eq!(
        committed["result"]["structuredContent"]["state"],
        "committed"
    );

    let new_base = git(repo.path(), &["rev-parse", "refs/heads/integration"]);
    let conflict_begin = server.call_tool(5, "tx_begin", json!({
        "target_ref":"refs/heads/integration", "base_oid":new_base, "request_id":"conflict-begin"
    }));
    let conflict_tx = conflict_begin["result"]["structuredContent"]["tx_id"]
        .as_str()
        .unwrap()
        .to_owned();
    git(repo.path(), &["checkout", "-B", "upstream", &new_base]);
    fs::write(
        repo.path().join("src/lib.rs"),
        "pub fn base() { 1; }\npub fn added() {}\n",
    )
    .unwrap();
    git(repo.path(), &["add", "src/lib.rs"]);
    git(repo.path(), &["commit", "-m", "upstream edit"]);
    let upstream = git(repo.path(), &["rev-parse", "HEAD"]);
    git(
        repo.path(),
        &["update-ref", "refs/heads/integration", &upstream, &new_base],
    );
    git(
        repo.path(),
        &["checkout", "-B", "conflict-candidate", &new_base],
    );
    fs::write(
        repo.path().join("src/lib.rs"),
        "pub fn base() { 2; }\npub fn added() {}\n",
    )
    .unwrap();
    git(repo.path(), &["add", "src/lib.rs"]);
    git(repo.path(), &["commit", "-m", "concurrent edit"]);
    let candidate = git(repo.path(), &["rev-parse", "HEAD"]);
    let conflict = server.call_tool(
        6,
        "tx_prepare",
        json!({"tx_id":conflict_tx,"head_oid":candidate}),
    );
    assert_eq!(
        conflict["result"]["structuredContent"]["state"],
        "conflict_detected"
    );
    let slice = server.call_tool(7, "tx_conflict_slice", json!({"tx_id":conflict_tx}));
    let slice = &slice["result"]["structuredContent"];
    assert_eq!(slice["conflict_class"], "same_symbol_write_write");
    assert_eq!(slice["integration_oid"], upstream);
    assert!(serde_json::to_vec(slice).unwrap().len() <= 4096);
    assert_eq!(
        git(repo.path(), &["rev-parse", "refs/heads/integration"]),
        upstream
    );
}
