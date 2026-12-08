"""Exercise Gate 2 reporting with synthetic evaluator fixtures, never Agent evidence."""
import contextlib
import copy
import io
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import gate2_online


class Gate2ReportingTests(unittest.TestCase):
    def fixture(self, directory, count=10):
        root = Path(directory)
        source = root / "source"
        source.mkdir()
        run = root / "target/online-gate2/test-report"
        run.mkdir(parents=True)
        groups, rows = [], []
        for group in range(1, 11):
            case = {"group": group}
            agents = []
            for side in ("left", "right"):
                prompt = f"synthetic reporting fixture {group} {side}"
                case[side] = {"prompt": prompt}
                agents.append({"prompt_sha256": gate2_online.digest(prompt),
                               "usage": {"input_tokens": 90, "output_tokens": 10}})
            groups.append(case)
            if group > count:
                continue
            row = {"group": group}
            for arm, wall_ms in (("serial", 1000), ("git_parallel", 800), ("mergetx", 600)):
                result = {"success": True, "wall_ms": wall_ms,
                          "first_merge_green": arm != "git_parallel",
                          "agents": copy.deepcopy(agents),
                          "usage": {"input_tokens": 180, "output_tokens": 20},
                          "repairs": [], "integration_oid": f"fixture-{group}"}
                if arm == "git_parallel":
                    result["repairs"] = [copy.deepcopy(agents[0])]
                if arm == "mergetx":
                    result["validated_integration_oid"] = result["integration_oid"]
                row[arm] = result
            rows.append(row)
        corpus = {"source_revision": "synthetic-fixture", "base_oid": "fixture-base",
                  "model": gate2_online.DEFAULT_MODEL, "task_groups": groups}
        (run / "corpus.json").write_text(json.dumps(corpus), encoding="utf-8")
        (run / "partial.json").write_text(json.dumps(rows), encoding="utf-8")
        return root, source, run, rows

    def report(self, fixture, extra=()):
        root, source, run, rows = fixture
        (run / "partial.json").write_text(json.dumps(rows), encoding="utf-8")
        output = root / "report.json"
        argv = ["gate2_online.py", "--resume-run", str(run), "--report-only",
                "--output", str(output), *extra]
        with patch.object(gate2_online, "ROOT", root), \
             patch.object(gate2_online, "SOURCE", source), \
             patch("sys.argv", argv), \
             patch.object(gate2_online, "run_agent", side_effect=AssertionError("report dispatched Agent")), \
             patch.object(gate2_online, "git", side_effect=AssertionError("report mutated Git")), \
             contextlib.redirect_stdout(io.StringIO()):
            gate2_online.main()
        return json.loads(output.read_text(encoding="utf-8"))

    def test_complete_unchanged_fixture_passes_numeric_gates(self):
        with tempfile.TemporaryDirectory() as directory:
            report = self.report(self.fixture(directory))
        self.assertEqual(report["status"], "complete")
        self.assertTrue(report["acceptance"]["gate_2_accepted"])
        self.assertTrue(report["acceptance"]["gate_3_implementation_allowed"])

    def test_partial_report_never_accepts_insufficient_groups(self):
        with tempfile.TemporaryDirectory() as directory:
            report = self.report(self.fixture(directory, count=3))
        self.assertEqual(report["status"], "incomplete")
        self.assertIn("real_task_groups", report["acceptance"]["failed_checks"])
        self.assertFalse(report["acceptance"]["gate_3_implementation_allowed"])
        self.assertIsNotNone(report["resume_command"])

    def test_report_paths_resolve_repository_root(self):
        with tempfile.TemporaryDirectory() as directory:
            _, source, run, rows = self.fixture(directory, count=3)
            report = self.report((source / "..", source, run.resolve(), rows))
        relative_run = Path("target/online-gate2/test-report")
        self.assertEqual(report["provenance"]["raw_evidence"], str(relative_run))
        self.assertEqual(
            report["resume_command"],
            f"python scripts/gate2_online.py --resume-run {relative_run.as_posix()}",
        )

    def test_same_prompt_across_arms_can_still_violate_original_corpus(self):
        with tempfile.TemporaryDirectory() as directory:
            fixture = self.fixture(directory)
            for arm in ("serial", "git_parallel", "mergetx"):
                fixture[3][0][arm]["agents"][0]["prompt_sha256"] = "changed"
            report = self.report(fixture)
        self.assertTrue(report["prompt_audit"][0]["same_across_arms"])
        self.assertFalse(report["prompt_audit"][0]["matches_original_corpus"])
        self.assertIn("preregistered_protocol_unchanged", report["acceptance"]["failed_checks"])
        self.assertFalse(report["acceptance"]["gate_3_implementation_allowed"])

    def test_corrected_timings_are_not_unchanged_preregistered_evidence(self):
        with tempfile.TemporaryDirectory() as directory:
            fixture = self.fixture(directory)
            fixture[3][0]["mergetx"]["wall_clock_test_correction_ms"] = 5
            report = self.report(fixture)
        self.assertIn("preregistered_protocol_unchanged", report["acceptance"]["failed_checks"])
        self.assertFalse(report["acceptance"]["gate_2_accepted"])

    def test_resume_rejects_silent_model_change(self):
        with tempfile.TemporaryDirectory() as directory:
            fixture = self.fixture(directory)
            with self.assertRaisesRegex(SystemExit, "corpus model"):
                self.report(fixture, extra=("--model", "different-model"))

    def test_workspace_dag_wait_timeout_is_retried_once_and_logged(self):
        failure = subprocess.CompletedProcess([], 101,
            stdout=b'test_2_three_node_dag_branch_inheritance_and_real_git_worktree FAILED\n',
            stderr=b'stdout={"error":"wait_timeout"}')
        success = subprocess.CompletedProcess([], 0, stdout=b"all tests passed", stderr=b"")
        with tempfile.TemporaryDirectory() as directory:
            target = Path(directory) / "target"
            with patch("gate2_online.command_with_timing", side_effect=[(failure, 12.0), (success, 7.0)]) as run:
                result, elapsed = gate2_online.run_tests(Path(directory), target)
            self.assertEqual(result.returncode, 0)
            self.assertEqual(result.gate2_retry_count, 1)
            self.assertEqual(elapsed, 19.0)
            self.assertEqual(run.call_count, 2)
            logs = list((target / "gate2-test-attempts").glob("*.json"))
            self.assertEqual(len(logs), 1)

    def test_workspace_test_failures_other_than_dag_timeout_are_not_retried(self):
        failure = subprocess.CompletedProcess([], 101, stdout=b"other test failed", stderr=b"")
        with tempfile.TemporaryDirectory() as directory:
            with patch("gate2_online.command_with_timing", return_value=(failure, 2.0)) as run:
                with self.assertRaisesRegex(RuntimeError, "workspace tests failed"):
                    gate2_online.run_tests(Path(directory), Path(directory) / "target")
            self.assertEqual(run.call_count, 1)


if __name__ == "__main__":
    unittest.main()
