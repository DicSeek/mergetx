"""Regression tests for evidence completeness and gate ordering."""
import copy
import json
from pathlib import Path
import unittest

from evaluate_gates import evaluate

PROTOCOL = json.loads((Path(__file__).resolve().parents[1] / "benchmarks/protocol.json").read_text(encoding="utf-8"))


def complete_evidence():
    return {
        "structural": {"case_count": 80, "false_conflict_resolution_rate": 1.0, "mismatches": 0,
                       "real_repository_oracle": {"status": "executed", "checks": [{"passed": True}, {"passed": True}]}},
        "api_skew": {"case_count": 15, "blocked_count": 15},
        "slices": {"reduction": {"count": 30, "median": 0.75}, "all_within_4096_bytes": True},
        "medium_repository": {"repository_rust_files": 337, "parseable_repository_rust_files": 324,
                              "incremental_ms": {"count": 60, "median": 99},
                              "invalid_source_files": 0, "nonmerged_count": 0},
        "history": {"eligible_cases": 40, "unexpected_fallback_rate": 0.9, "fidelity_failures": 0, "syntax_failures": 0},
        "historical_symbol_replay": {"eligible_cases": 80, "unexpected_fallback_rate": 0.1, "fidelity_failures": 0, "syntax_failures": 0},
        "validation_comparison": {"summaries": {"warm": {"median_reduction": 0.2}}, "rows": [{"passed": True}]},
    }


class Gates(unittest.TestCase):
    def test_missing_evidence_cannot_pass(self):
        result = evaluate({}, PROTOCOL)
        self.assertFalse(result["gate_1_accepted"])
        self.assertFalse(result["gate_2_implementation_allowed"])

    def test_gate_one_pass_does_not_unlock_gate_three(self):
        result = evaluate(complete_evidence(), PROTOCOL)
        self.assertTrue(result["gate_1_accepted"])
        self.assertTrue(result["gate_2_implementation_allowed"])
        self.assertFalse(result["gate_3_implementation_allowed"])

    def test_individual_threshold_failures_block_gate_two(self):
        changes = [
            ("api_skew", "blocked_count", 14),
            ("slices", "all_within_4096_bytes", False),
            ("historical_symbol_replay", "unexpected_fallback_rate", 0.15),
            ("historical_symbol_replay", "fidelity_failures", 1),
            ("medium_repository", "repository_rust_files", 99),
        ]
        for section, key, value in changes:
            with self.subTest(section=section, key=key):
                report = copy.deepcopy(complete_evidence())
                report[section][key] = value
                result = evaluate(report, PROTOCOL)
                self.assertFalse(result["gate_1_accepted"])
                self.assertFalse(result["gate_2_implementation_allowed"])

    def test_latency_threshold_is_exclusive(self):
        report = complete_evidence()
        report["medium_repository"]["incremental_ms"]["median"] = 300
        self.assertFalse(evaluate(report, PROTOCOL)["gate_1_accepted"])

    def test_pivot_threshold_is_preserved(self):
        report = complete_evidence()
        report["historical_symbol_replay"]["unexpected_fallback_rate"] = 0.41
        self.assertTrue(evaluate(report, PROTOCOL)["merger_pivot_required"])


if __name__ == "__main__":
    unittest.main()
