# mergetx

English | [简体中文](README.zh-CN.md)

`mergetx` is a Rust-only, local merge kernel for concurrent coding tasks. It aligns Rust declarations with Tree-sitter byte spans, merges independent declarations without reprinting source, checks the candidate with Cargo, and advances an integration ref with Git compare-and-swap. Its current supported content profile is UTF-8 source, repository-relative UTF-8 Git paths, and Rust syntax covered by the analyzer. Non-UTF-8 source blobs and non-UTF-8 file paths must be routed through native Git outside the automatic merge API.

The implementation includes the Gate 1 Rust workflow, a seven-tool stdio MCP server, and a [single-task OrchRuntime finalize adapter](docs/orch-runtime-integration.md). The ten-group Gate 2 online comparison is complete but failed its wall-time and protocol-integrity gates; Gate 3 TypeScript/TSX support has not started.

## Build

Install Rust 1.88 or newer and Git, then run:

```powershell
cargo build --workspace --locked --release
cargo test --workspace --locked
```

The executable is `target/release/mergetx.exe` on Windows and `target/release/mergetx` on Unix.

## Offline commands

All commands emit JSON. The analyzer reads source only and never starts a repository process.

```powershell
mergetx analyze src/router.rs --path src/router.rs
mergetx diff-symbols base.rs candidate.rs --path src/router.rs
mergetx merge --base base.rs --ours integration.rs --theirs task.rs --path src/router.rs --output merged.rs
```

Exit codes are `0` for a merged/successful result, `1` for a symbol conflict, `2` for an explicit opaque fallback, and `3` for a command or validation failure. `merge` writes an output file only when the merge succeeded and refuses to overwrite any input.

## Transaction workflow

Create an integration branch that is not checked out in any worktree. Each task must be committed to a candidate Git commit that descends from the begin snapshot.

```powershell
mergetx tx --repo . begin --target-ref refs/heads/orch/integration --request-id task-42-begin
mergetx tx --repo . lease mtx_<id> --symbols src/router.rs::method:Router::verify_token
mergetx tx --repo . prepare mtx_<id> --head <candidate-commit>
mergetx tx --repo . commit mtx_<id> --commit-token <token> --request-id task-42-commit
```

On a conflict, run `mergetx tx slice <tx_id>`, patch the allowed symbols, create a new candidate commit based on the latest integration ref, then call `prepare` again. Lease overlap reports are advisory; they never block a transaction. Reusing a `request_id` with different arguments is rejected.

Transaction state is stored in `<common-git-dir>/mergetx/ledger.sqlite3` with WAL and full synchronous durability. Candidate objects are ordinary Git commits. Commit advancement uses `git update-ref <ref> <new> <expected>`; the working tree and checked-out branch are not used as a merge destination. Commit `Cargo.lock` before calling `prepare`; metadata and validation use `--locked` so validation cannot silently resolve a different dependency set.

The optional repository configuration file `.mergetx.json` is:

```json
{
  "limits": { "timeout_secs": 180, "max_output_bytes": 8388608 },
  "max_rebase_retries": 2,
  "ttl_secs": 900,
  "forbidden_paths": ["secrets"]
}
```

Cargo metadata, checks and tests run only for a local repository the caller trusts. They can execute build scripts and procedural macros. Process arguments are passed directly without a shell; Windows uses a Job Object and all process output and run time are bounded.

## Merge boundary

The automatic Rust merge whitelist covers independent functions, methods, modules, traits, types and simple private `use` declarations. A same-symbol double write becomes a conflict; field and variant edits to one declaration therefore require review. Function bodies are never combined statement by statement.

The parser explicitly marks macros, `#[cfg]`, procedural derives/attributes, public re-exports, glob/nested imports, invalid syntax and non-Rust files as opaque. Unchanged opaque symbols may stay in place while other declarations merge. Editing an opaque region requires native Git text merge, and any conflict or failed compiler check prevents ref advancement. The native Git fallback is a safety boundary; it does not guarantee that a textual merge preserves meaning.

References discovered by Tree-sitter are approximate lexical candidates. Rustc through `cargo check` is the semantic oracle. Any workspace-level or opaque change widens validation to workspace `cargo check` and `cargo test`.

## Verification and reproducible evidence

The workspace suite covers parser and merge invariants, 40 frozen synthetic three-way cases, 15 compiler-checked interface write-skew injections, malformed input, UTF-8/CRLF and trivia fidelity, Git CAS retries, request idempotency, leases, crash reconciliation, process-group timeouts and output limits.

The real-source manifest in `benchmarks/real-stage1a.json` pins eight `orch-runtime` source file hashes and a Git revision. It contains no source bytes. To run the 40 real-source semi-synthetic cases, set `MERGETX_ORCH_RUNTIME_PATH` to a read-only checkout at that revision:

```powershell
$env:MERGETX_ORCH_RUNTIME_PATH = '<path-to-orch-runtime>'
cargo test -p mergetx-merge --test oracle real_orch_runtime
```

For timing, use a separate disposable clone. The benchmark requires a `.mergetx-oracle-clone` marker containing `disposable` and restores its eight changed source files before returning.

```powershell
git -c core.autocrlf=false clone --no-hardlinks <orch-runtime-source> $env:TEMP\orch-runtime-source
git -c core.autocrlf=false clone --no-hardlinks $env:TEMP\orch-runtime-source $env:TEMP\orch-runtime-oracle
Set-Content -NoNewline $env:TEMP\orch-runtime-oracle\.mergetx-oracle-clone 'disposable'
Add-Content $env:TEMP\orch-runtime-oracle\.git\info\exclude '/.mergetx-oracle-clone'
cargo run --release -p mergetx-merge --example benchmark -- benchmarks/latest-results.json $env:TEMP\orch-runtime-source $env:TEMP\orch-runtime-oracle
```

The current run used 40 synthetic and 40 pinned-source semi-synthetic pairs. Git's line merger reported a conflict on 60 expected-success samples; mergetx resolved all 60. All 80 outcomes matched the frozen oracle, and unchanged-symbol bytes were preserved. The report records the small-file Tier 0 median on the current Windows host. The modified disposable `orch-runtime` clone passed `cargo check --workspace --all-targets --locked` and `cargo test --workspace --locked`.

`benchmarks/latest-results.json` is the 80-case structural smoke report above. `benchmarks/gate1-results.json` adds the 100–500-file incremental timing, historical Rust edit replays, bounded conflict-slice distribution, cold/warm incremental-versus-full Cargo checks, and the Gate 1 threshold evaluation. `benchmarks/gate1-corpus.json` pins source commits and SHA-256 digests; it contains no third-party source bytes. Read the evaluated `acceptance.failed_checks` before treating Gate 1 as passed.

The Gate 1 runner reads source from pinned local `orch-runtime`, `clap`, `today`, and Rust router checkouts. Prepare the disposable `orch-runtime` clone as described above and a `clap` checkout under `target/benchmark-sources/clap`, or pass alternate repository paths:

```powershell
python scripts/gate1.py freeze
python scripts/gate1.py run
# Optional source overrides: --source today=<path-to-today> --source router=<path-to-router>
```

`freeze` writes commit IDs and blob hashes only; `run` refuses source drift and stores raw source snapshots, Cargo output, and transaction fixtures under ignored `target/gate1-runs/`. Historical symbol replays isolate one actual function or method edit from its original commit to measure whitelist fallback rate; separate rows retain observed multi-branch history. Conflict slices are compared against the complete Git conflict-marked file plus rendered compiler diagnostics. Raw Cargo JSON transport sizes are reported separately. Fixed local repair checks verify the slice repair contract; they do not measure Agent success or token cost.

Gate 1 acceptance and its offline evidence are in `benchmarks/gate1-results.json`. The completed Gate 2 serial, naive Git-parallel, and Mergetx Agent comparison is in `benchmarks/gate2-results.json`; it reports observed model usage and task outcomes, and marks Gate 2 false because wall time and the unchanged-protocol audit failed. Gate 3 remains blocked.

Run `cargo run -p mergetx-merge --example benchmark -- benchmarks/run.json` for the source-free synthetic suite. Run `python scripts/check_licenses.py` for the dependency expression audit. Review [LICENSE](LICENSE) before publishing.

## License

GPL-3.0-only. See [LICENSE](LICENSE).
