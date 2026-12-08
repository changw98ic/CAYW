#!/usr/bin/env python3
"""Offline self-tests for trace_check.py and swebench_regress.py (no model, no network)."""

from __future__ import annotations

import importlib.util
import io
import json
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent


def _load(name: str):
    spec = importlib.util.spec_from_file_location(name, HERE / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


trace_check = _load("trace_check")
swebench_regress = _load("swebench_regress")

SID = "11111111-2222-3333-4444-555555555555"


class Events:
    """Builds EventRecord rows in the cayw-core serde shape."""

    def __init__(self, session=SID):
        self.session, self.rows, self.sequence = session, [], 0

    def add(self, event):
        self.rows.append({"protocol_version": 4, "session_id": self.session, "cursor": len(self.rows) + 1,
                          "timestamp": 1, "attempt": None, "event": event})
        return self

    def capability(self, name, outcome, arguments=None):
        self.sequence += 1
        return self.add({"type": "capability_settled", "call": {
            "key": {"execution_id": "exec-1", "sequence": self.sequence}, "name": name,
            "arguments": arguments or {}, "outcome": outcome, "stage": "settled"}})

    def ok(self, name, arguments=None, **result):
        return self.capability(name, {"type": "completed", "result": result}, arguments)

    def failed(self, name, arguments=None):
        return self.capability(name, {"type": "failed", "error": "boom"}, arguments)

    def final(self, text="done"):
        return self.add({"type": "agent", "event": {"type": "message_end", "message": {
            "role": "assistant", "content": [{"type": "text", "text": text}]}}})

    def tool_call_message(self):
        return self.add({"type": "agent", "event": {"type": "message_end", "message": {
            "role": "assistant", "content": [{"type": "toolCall", "id": "c1", "name": "execute_code",
                                              "arguments": {}}]}}})


def run_checks(rows, max_repeats=3):
    sessions, results = trace_check.sessions_from(rows)
    for session in sessions:
        results.extend(trace_check.check_session(session, max_repeats))
    return {r.check: r for r in results}


class VerificationCheck(unittest.TestCase):
    def test_passes_with_successful_test_run_before_final(self):
        rows = Events().tool_call_message().ok("fs.write").ok("test.run", success=True, exit_code=0).final().rows
        self.assertEqual(run_checks(rows)["verified_before_final"].status, "PASSED")

    def test_fails_without_any_verification(self):
        rows = Events().ok("fs.write").final().rows
        result = run_checks(rows)["verified_before_final"]
        self.assertEqual(result.status, "FAILED")
        self.assertIn("0 verification", result.detail)

    def test_failing_test_run_does_not_count(self):
        rows = Events().ok("test.run", success=False, exit_code=1).final().rows
        self.assertEqual(run_checks(rows)["verified_before_final"].status, "FAILED")

    def test_mutation_after_last_verification_fails(self):
        rows = Events().ok("check.run", success=True, exit_code=0).ok("fs.patch").final().rows
        result = run_checks(rows)["verified_before_final"]
        self.assertEqual(result.status, "FAILED")
        self.assertIn("fs.patch", result.detail)

    def test_tool_call_message_is_not_a_final_answer(self):
        rows = Events().tool_call_message().rows
        self.assertEqual(run_checks(rows)["verified_before_final"].status, "SKIPPED")

    def test_direct_tool_execution_end_counts(self):
        events = Events().add({"type": "agent", "event": {"type": "tool_execution_end", "duration_ms": 3,
                               "call": {"id": "t1", "name": "test.run", "arguments": {"profile": "unit"}},
                               "result": {"is_error": False, "outcome_unknown": False,
                                          "structured_content": {"success": True, "exit_code": 0}}}})
        self.assertEqual(run_checks(events.final().rows)["verified_before_final"].status, "PASSED")


class OutcomeUnknownCheck(unittest.TestCase):
    def test_unreconciled_capability_fails(self):
        rows = Events().capability("fs.write", {"type": "outcome_unknown", "error": "lost"}).final().rows
        result = run_checks(rows)["outcome_unknown_reconciled"]
        self.assertEqual(result.status, "FAILED")
        self.assertIn("exec-1/1", result.detail)

    def test_reconciled_capability_passes(self):
        events = Events().capability("fs.write", {"type": "outcome_unknown", "error": "lost"})
        events.add({"type": "capability_reconciled", "reconciliation": {},
                    "call": {"key": {"execution_id": "exec-1", "sequence": 1}}})
        self.assertEqual(run_checks(events.final().rows)["outcome_unknown_reconciled"].status, "PASSED")

    def test_recovered_unknown_tool_call_needs_reconciled(self):
        events = Events().add({"type": "attempt_recovered", "lease": None, "unknown_call_ids": ["call-9"],
                               "not_executed_call_ids": [], "executions": [], "capabilities": []})
        self.assertEqual(run_checks(events.rows)["outcome_unknown_reconciled"].status, "FAILED")
        events.add({"type": "reconciled", "reconciliation": {"call_id": "call-9"}})
        self.assertEqual(run_checks(events.rows)["outcome_unknown_reconciled"].status, "PASSED")


class RepeatedFailureCheck(unittest.TestCase):
    def test_three_identical_failures_fail(self):
        events = Events()
        for _ in range(3):
            events.failed("test.run", {"profile": "unit"})
        result = run_checks(events.rows)["no_repeated_failures"]
        self.assertEqual(result.status, "FAILED")
        self.assertIn("3x", result.detail)

    def test_success_in_between_resets(self):
        events = Events().failed("test.run").failed("test.run").ok("test.run", success=True).failed("test.run")
        self.assertEqual(run_checks(events.rows)["no_repeated_failures"].status, "PASSED")

    def test_different_arguments_are_different_places(self):
        events = Events().failed("fs.read", {"path": "a"}).failed("fs.read", {"path": "b"}).failed("fs.read", {"path": "c"})
        self.assertEqual(run_checks(events.rows)["no_repeated_failures"].status, "PASSED")

    def test_threshold_is_configurable(self):
        events = Events().failed("lint.run").failed("lint.run")
        self.assertEqual(run_checks(events.rows, max_repeats=2)["no_repeated_failures"].status, "FAILED")


class Loading(unittest.TestCase):
    def test_pages_are_merged_deduplicated_and_ordered(self):
        rows = Events().ok("test.run", success=True).final().rows
        pages = [[rows[1]], [rows[0], rows[1]]]  # overlapping, out of order pages
        results = run_checks(pages)
        self.assertEqual(results["record_integrity"].status, "PASSED")
        self.assertEqual(results["verified_before_final"].status, "PASSED")

    def test_cursor_gap_is_reported(self):
        rows = Events().ok("fs.read").ok("fs.read").final().rows
        del rows[1]
        self.assertEqual(run_checks(rows)["record_integrity"].status, "FAILED")

    def test_jsonl_and_wrapped_object(self):
        rows = Events().ok("test.run", success=True).final().rows
        with tempfile.TemporaryDirectory() as tmp:
            jsonl, wrapped = Path(tmp, "e.jsonl"), Path(tmp, "runtime.json")
            jsonl.write_text("".join(json.dumps(r) + "\n" for r in rows))
            wrapped.write_text(json.dumps({"session": {}, "events": rows}))
            out = io.StringIO()
            self.assertEqual(trace_check.run([jsonl, wrapped], out=out), 0)
            self.assertIn("8 passed", out.getvalue())

    def test_legacy_v1_host_capability_records(self):
        events = Events()
        events.add({"type": "host", "kind": "capability_started",
                    "data": {"id": "x", "capability": "test.run", "arguments": {}}})
        events.add({"type": "host", "kind": "capability_settled",
                    "data": {"id": "x", "result": {"ok": True, "value": {"success": True, "exit_code": 0}}}})
        self.assertEqual(run_checks(events.final().rows)["verified_before_final"].status, "PASSED")


class RecordedEvidence(unittest.TestCase):
    """The SWE-bench Pro batch record states batches 1 and 3 had no test.run calls."""

    def test_swe_bench_batches_1_and_3_are_caught(self):
        out = io.StringIO()
        path = ROOT / "docs" / "validation" / "swe-bench-pro-v2-sol-batches-01-03.json"
        self.assertEqual(trace_check.run([path], out=out), 1)
        failed = {line.split("::")[1] for line in out.getvalue().splitlines() if " FAILED" in line}
        expected = {f"batch-1/task-{n}" for n in range(1, 6)} | {f"batch-3/task-{n}" for n in range(11, 16)}
        self.assertEqual(failed, expected)
        self.assertIn("10 failed", out.getvalue())


class SwebenchRegress(unittest.TestCase):
    def test_committed_set_matches_record(self):
        built = swebench_regress.build_set(json.loads(swebench_regress.SOURCE.read_text()))
        committed = json.loads(swebench_regress.SET_FILE.read_text())
        self.assertEqual(built, committed)
        self.assertEqual([t["number"] for t in committed["tasks"]], list(swebench_regress.FIXED_TASKS))
        self.assertEqual(len(committed["tasks"]), 5)

    def test_run_refuses_without_authorization(self):
        with tempfile.TemporaryDirectory() as tmp:
            code = swebench_regress.main(["run", "--driver", "false", "--out", tmp])
            self.assertEqual(code, 3)
            self.assertEqual(list(Path(tmp).iterdir()), [])

    def test_dry_run_driver_round_trip_and_compare(self):
        committed = json.loads(swebench_regress.SET_FILE.read_text())
        with tempfile.TemporaryDirectory() as tmp:
            # A fake driver copies the recorded baseline; no model, no network.
            fake = Path(tmp, "fake_driver.py")
            fake.write_text(
                "import json,sys\n"
                f"tasks={{t['instance_id']: dict(t['baseline'], instance_id=t['instance_id']) for t in {committed['tasks']!r}}}\n"
                "json.dump(tasks[sys.argv[1]], open(sys.argv[2], 'w'))\n")
            out = Path(tmp, "out")
            driver = f"{sys.executable} {fake} {{instance_id}} {{result}}"
            self.assertEqual(swebench_regress.main(["run", "--allow-model-calls", "--driver", driver,
                                                    "--out", str(out)]), 0)
            self.assertEqual(swebench_regress.main(["compare", str(swebench_regress.SOURCE),
                                                    str(out / "results.json")]), 0)
            results = json.loads((out / "results.json").read_text())
            results["results"][0]["state"] = "unresolved"
            results["results"][1]["tests_passed"] = 0
            worse = Path(tmp, "worse.json")
            worse.write_text(json.dumps(results))
            lines, regressions = swebench_regress.compare(
                json.loads(swebench_regress.SOURCE.read_text()), results,
                [t["instance_id"] for t in committed["tasks"]])
            self.assertEqual(regressions, 2)
            self.assertEqual(swebench_regress.main(["compare", str(swebench_regress.SOURCE), str(worse)]), 1)


if __name__ == "__main__":
    unittest.main(verbosity=2)
