"""Fail-closed evaluation of frozen engineering thresholds, never estimates evidence."""
import argparse
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def evaluate(report, protocol):
    thresholds = protocol["gate_1"]
    structural = report.get("structural", {})
    api = report.get("api_skew", {})
    slices = report.get("slices", {})
    medium = report.get("medium_repository", {})
    history = report.get("history", {})
    symbol_replay = report.get("historical_symbol_replay", {})
    comparison = report.get("validation_comparison", {})
    checks = {}

    def minimum(key, value, limit):
        checks[key] = {"passed": isinstance(value, (int, float)) and value >= limit, "observed": value, "minimum": limit}

    def maximum(key, value, limit, exclusive=False):
        checks[key] = {"passed": isinstance(value, (int, float)) and (value < limit if exclusive else value <= limit), "observed": value, "maximum_exclusive" if exclusive else "maximum": limit}

    minimum("structural_cases", structural.get("case_count"), 40)
    minimum("false_conflict_resolution", structural.get("false_conflict_resolution_rate"), thresholds["false_conflict_resolution_rate_min"])
    maximum("structural_oracle_mismatches", structural.get("mismatches"), 0)
    oracle = structural.get("real_repository_oracle", {})
    checks["real_workspace_check_and_test"] = {"passed": oracle.get("status") == "executed" and len(oracle.get("checks", [])) >= 2 and all(c.get("passed") is True for c in oracle.get("checks", []))}
    minimum("api_skew_cases", api.get("case_count"), thresholds["api_skew_injections_min"])
    rate = api.get("blocked_count", 0) / api["case_count"] if api.get("case_count", 0) else None
    minimum("api_skew_block_rate", rate, thresholds["api_skew_block_rate_min"])
    minimum("slice_cases", slices.get("reduction", {}).get("count"), 1)
    minimum("slice_median_reduction", slices.get("reduction", {}).get("median"), thresholds["slice_median_reduction_min"])
    checks["slice_budget"] = {"passed": slices.get("all_within_4096_bytes") is True}
    minimum("medium_rust_files", medium.get("repository_rust_files"), thresholds["tier0_incremental_repository_files_min"])
    maximum("medium_rust_files_upper", medium.get("repository_rust_files"), thresholds["tier0_incremental_repository_files_max"])
    minimum("increment_samples", medium.get("incremental_ms", {}).get("count"), 5)
    maximum("increment_median_ms", medium.get("incremental_ms", {}).get("median"), thresholds["tier0_incremental_median_ms_max_exclusive"], True)
    minimum("medium_parseable_rust_files", medium.get("parseable_repository_rust_files"), thresholds["tier0_incremental_repository_files_min"])
    maximum("medium_nonmerged", medium.get("nonmerged_count"), 0)
    minimum("historical_whitelist_cases", symbol_replay.get("eligible_cases"), 40)
    maximum("unexpected_fallback_rate", symbol_replay.get("unexpected_fallback_rate"), thresholds["unexpected_fallback_rate_max_exclusive"], True)
    maximum("historical_fidelity_failures", symbol_replay.get("fidelity_failures"), 0)
    maximum("historical_syntax_failures", symbol_replay.get("syntax_failures"), 0)
    summaries = comparison.get("summaries", {})
    speed_advantage = any(s.get("median_reduction", 0) > 0 for s in summaries.values())
    all_validation_green = bool(comparison.get("rows")) and all(r.get("passed") is True for r in comparison.get("rows", []))
    checks["incremental_validation_advantage"] = {"passed": speed_advantage and all_validation_green, "speed_advantage": speed_advantage, "all_runs_passed": all_validation_green}
    failed = [name for name, result in checks.items() if not result["passed"]]
    observed_rate = symbol_replay.get("unexpected_fallback_rate")
    pivot = isinstance(observed_rate, (int, float)) and observed_rate > thresholds["merger_pivot_fallback_rate"]
    return {"gate_1_accepted": not failed, "gate_2_implementation_allowed": not failed,
            "gate_2_accepted": False, "gate_3_implementation_allowed": False,
            "failed_checks": failed, "merger_pivot_required": pivot,
            "checks": checks, "online_experiment_required_for_gate_2": True}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    report = json.loads(args.report.read_text(encoding="utf-8"))
    protocol = json.loads((ROOT / "benchmarks/protocol.json").read_text(encoding="utf-8"))
    report["acceptance"] = evaluate(report, protocol)
    report["gate_1_accepted"] = report["acceptance"]["gate_1_accepted"]
    args.report.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
