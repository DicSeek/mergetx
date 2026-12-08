"""Freeze and run Gate 1 evidence without changing any source repository.

All source bytes are read from Git objects at pinned revisions. Third-party
bytes and raw compiler output stay under target/; manifests contain hashes only.
"""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = ROOT / "benchmarks/gate1-corpus.json"


def command(argv, cwd=ROOT, timeout=240, env=None, allowed=(0,)):
    result = subprocess.run(
        [str(arg) for arg in argv], cwd=cwd, capture_output=True,
        timeout=timeout, env=env, check=False,
    )
    if result.returncode not in allowed:
        raise RuntimeError(f"command failed ({result.returncode}): {argv}\n"
                           + result.stderr.decode("utf-8", errors="replace")[-4000:])
    return result


def git(repo, *args):
    return command(["git", *args], cwd=repo).stdout


def sha(data):
    return hashlib.sha256(data).hexdigest()


def save(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def sources(values):
    result = {
        "orch": ROOT / "target/orch-runtime-oracle",
        "clap": ROOT / "target/benchmark-sources/clap",
        "today": ROOT.parent / "today",
        "router": ROOT.parent / "rust路由程序",
    }
    for value in values:
        label, path = value.split("=", 1)
        result[label] = Path(path).resolve()
    return result


def blob(repo, commit, path):
    return git(repo, "show", f"{commit}:{path}")


def freeze(repos):
    pins = {
        "orch": ("origin/local-dev-history", "https://github.com/DicSeek/orch-runtime"),
        "clap": ("HEAD", "https://github.com/clap-rs/clap"),
        "today": ("HEAD", "local:today"),
        "router": ("HEAD", "local:rust-router"),
    }
    manifest = {
        "schema_version": 1,
        "sampling": {
            "history": "First 100 modified Rust files per repository, newest first-parent commit first, paths sorted; up to 100 commits. No outcome-based filtering.",
            "counterpart": "Historical Base->Head edit paired with an independent private no-op function appended to Base. Semi-synthetic, not an observed concurrent Agent pair.",
            "observed_concurrency": "Additionally include overlapping Rust files of actual clap merge parents, common Git merge-base, up to 40 pairs; no synthetic counterpart for these cases.",
            "medium": "All tracked Rust files at pinned clap revision; 12 evenly spaced files with a nonopaque function, five fresh edits each; full inventory hash scan included in each timed increment.",
            "slices": "First 40 history cases that structurally conflict when the same nonopaque function is edited on both sides, plus all 15 API injections. The Git baseline is the complete merge-file conflict output and diagnostics, not all three historical source versions. Native raw Cargo JSON diagnostics are retained separately.",
            "repetitions": 5,
            "eligibility": "Inputs classified before merging: syntax valid, no changed opaque symbols, no rename/move, no detached non-whitespace trivia edits. Exclusions and every fallback remain in report.",
        },
        "repositories": [],
        "history": [],
    }
    for label, (reference, url) in pins.items():
        repo = repos[label]
        revision = git(repo, "rev-parse", reference).decode().strip()
        manifest["repositories"].append({"id": label, "repository": url, "revision": revision})
        commits = git(repo, "rev-list", "--first-parent", "--max-count=100", revision).decode().splitlines()
        count = 0
        for commit in commits:
            parents = git(repo, "rev-list", "--parents", "-n", "1", commit).decode().split()
            if len(parents) < 2:
                continue
            parent = parents[1]
            paths = git(repo, "diff", "--name-only", "--diff-filter=M", parent, commit, "--", "*.rs").decode().splitlines()
            for path in sorted(paths):
                before, after = blob(repo, parent, path), blob(repo, commit, path)
                try:
                    before.decode("utf-8")
                    after.decode("utf-8")
                except UnicodeDecodeError:
                    continue
                manifest["history"].append({
                    "id": f"{label}-{count:03}", "repository": label, "base_oid": parent,
                    "head_oid": commit, "path": path, "base_sha256": sha(before),
                    "head_sha256": sha(after),
                })
                count += 1
                if count == 100:
                    break
            if count == 100:
                break
    clap = repos["clap"]
    revision = next(p["revision"] for p in manifest["repositories"] if p["id"] == "clap")
    count = 0
    for merge in git(clap, "rev-list", "--merges", "--max-count=30", revision).decode().splitlines():
        parents = git(clap, "rev-list", "--parents", "-n", "1", merge).decode().split()
        if len(parents) != 3:
            continue
        common = command(["git", "merge-base", parents[1], parents[2]], cwd=clap, allowed=(0, 1))
        if not common.stdout.strip():
            continue
        base = common.stdout.decode().strip()
        left = set(git(clap, "diff", "--name-only", "--diff-filter=M", base, parents[1], "--", "*.rs").decode().splitlines())
        right = set(git(clap, "diff", "--name-only", "--diff-filter=M", base, parents[2], "--", "*.rs").decode().splitlines())
        for path in sorted(left & right):
            before, ours, theirs = (blob(clap, rev, path) for rev in [base, parents[1], parents[2]])
            for data in [before, ours, theirs]:
                data.decode("utf-8")
            manifest["history"].append({"id": f"clap-concurrent-{count:03}", "repository": "clap", "base_oid": base,
                "head_oid": parents[1], "theirs_oid": parents[2], "observed_merge_oid": merge, "path": path,
                "base_sha256": sha(before), "head_sha256": sha(ours), "theirs_sha256": sha(theirs)})
            count += 1
            if count == 100:
                break
        if count == 100:
            break
    files = [path for path in git(clap, "ls-tree", "-r", "--name-only", revision).decode().splitlines() if path.endswith(".rs")]
    manifest["medium"] = {
        "repository": "clap", "revision": revision,
        "files": [{"path": path, "sha256": sha(blob(clap, revision, path))} for path in sorted(files)],
    }
    save(MANIFEST, manifest)
    print(f"Frozen {len(manifest['history'])} history cases and {len(files)} medium-repository Rust files", flush=True)


def run(repos, output):
    manifest = json.loads(MANIFEST.read_text(encoding="utf-8"))
    run_dir = ROOT / "target/gate1-runs" / str(time.time_ns())
    run_dir.mkdir(parents=True)
    inputs = {"history": [], "medium": []}
    for case in manifest["history"]:
        repo = repos[case["repository"]]
        before = blob(repo, case["base_oid"], case["path"])
        after = blob(repo, case["head_oid"], case["path"])
        if sha(before) != case["base_sha256"] or sha(after) != case["head_sha256"]:
            raise RuntimeError(f"source hash changed: {case['id']}")
        item = {**case, "base": before.decode("utf-8"), "ours": after.decode("utf-8")}
        if "theirs_oid" in case:
            data = blob(repo, case["theirs_oid"], case["path"])
            if sha(data) != case["theirs_sha256"]:
                raise RuntimeError(f"peer source hash changed: {case['id']}")
            item["theirs"] = data.decode("utf-8")
        inputs["history"].append(item)
    for file in manifest["medium"]["files"]:
        data = blob(repos["clap"], manifest["medium"]["revision"], file["path"])
        if sha(data) != file["sha256"]:
            raise RuntimeError(f"medium source hash changed: {file['path']}")
        inputs["medium"].append({"path": file["path"], "source": data.decode("utf-8")})
    save(run_dir / "inputs.json", inputs)
    print(f"Running static, transaction/slice and verification experiments; raw evidence: {run_dir}", flush=True)
    runner_args = [
        "cargo", "run", "--release", "--locked", "-p", "mergetx-tx", "--example", "gate1", "--",
        run_dir / "inputs.json", run_dir, ROOT,
    ]
    with (run_dir / "runner.stdout.log").open("wb") as stdout, (run_dir / "runner.stderr.log").open("wb") as stderr:
        result = subprocess.run([str(arg) for arg in runner_args], cwd=ROOT, stdout=stdout, stderr=stderr, timeout=1800, check=False)
    if result.returncode:
        raise RuntimeError(f"runner failed; retained partial evidence and logs at {run_dir}")
    measured = json.loads((run_dir / "measurements.json").read_text(encoding="utf-8"))
    print("Running the frozen 80-case structural and real workspace compiler/test oracle", flush=True)
    command([
        "cargo", "run", "--release", "--locked", "-p", "mergetx-merge", "--example", "benchmark", "--",
        run_dir / "structural.json", repos["orch"], repos["orch"],
    ], timeout=900)
    measured["structural"] = json.loads((run_dir / "structural.json").read_text(encoding="utf-8"))
    measured["provenance"] = {"manifest_sha256": sha(MANIFEST.read_bytes()), "raw_evidence": str(run_dir.relative_to(ROOT)), "source_bytes_bundled": False}
    measured["online_agents"] = {"status": "not_run", "reason": "Gate 2 requires Gate 1 acceptance and observed Agent runs with model, usage and task oracles."}
    save(output, measured)
    command([sys.executable, ROOT / "scripts/evaluate_gates.py", "--report", output])
    print(json.dumps(json.loads(output.read_text(encoding="utf-8"))["acceptance"], ensure_ascii=False, indent=2))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["freeze", "run"])
    parser.add_argument("--source", action="append", default=[], metavar="ID=PATH")
    parser.add_argument("--output", type=Path, default=ROOT / "benchmarks/gate1-results.json")
    args = parser.parse_args()
    repos = sources(args.source)
    if args.action == "freeze":
        freeze(repos)
    else:
        run(repos, args.output)


if __name__ == "__main__":
    main()
