# OrchRuntime integration

The adapter is developed against `DicSeek/orch-runtime` commit `eccc6d8d7d26445b36f490fe678d752503e274d2`. Its reviewable changes are preserved in [`benchmarks/orch-runtime-integration.patch`](../benchmarks/orch-runtime-integration.patch), including the configuration, scheduler, finalize path and regression tests. The local development checkout is `target/orch-runtime-integration`; that ignored checkout is not the only copy of the changes.

Apply the patch to a disposable checkout of the pinned revision:

```powershell
git -C <orch-checkout> apply --check --ignore-whitespace <mergetx-checkout>/benchmarks/orch-runtime-integration.patch
git -C <orch-checkout> apply --ignore-whitespace <mergetx-checkout>/benchmarks/orch-runtime-integration.patch
```

The whitespace option accommodates different LF/CRLF checkout settings. The patch is an integration deliverable with upstream source context, licensed GPL-3.0-only; the benchmark corpus manifests continue to contain source revisions and hashes rather than source snapshots.

Use `path_conflict_policy = "mergetx"` and configure `mergetx_bin` for every registered repository. Both scheduler entry points pass that policy into task claiming. Mergetx mode admits overlapping single-task writers, then the finalize adapter validates and advances the integration ref through Mergetx's CAS transaction. `serialize` continues to use path reservations. The adapter rejects `dispatch_graph` under Mergetx policy because it does not provide an atomic multi-candidate graph transaction.

Run the integration checks from the patched checkout:

```powershell
$env:MERGETX_BIN = '<mergetx-checkout>/target/release/mergetx.exe'
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

`MERGETX_BIN` enables the real finalize adapter tests. Without it those two tests return early; a green test command without this variable does not establish real Mergetx finalization coverage. Tests for concurrent overlapping claims, preserved serialization, configuration and unsupported graph rejection do not need that variable.

Gate 2 online acceptance is separate from adapter correctness. The online runner uses the unmodified pinned OrchRuntime source as its task repository and calls the Mergetx CLI from the benchmark harness. Its timings measure that harness, not the OrchRuntime scheduler's dispatch overhead. The frozen ten-group run, raw events and provider interruption are described in `benchmarks/README.md` and the Gate 2 results report.
