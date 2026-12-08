#!/usr/bin/env python3
"""Offline checks over recorded CAYW Core event records.

Reads what CAYW already writes, never a live Runtime and never a model:

* ``EventRecord`` streams (``cayw-core::types::EventRecord``) as JSONL, a JSON
  array, a JSON array of ``session.events`` pages, or an object with an
  ``events`` list (the ``*-runtime.json`` validation exports).  Pages from
  ``session.events`` exclude ``after``; concatenated pages are re-ordered by
  ``(session_id, cursor)`` and exact duplicates are dropped.  A conflicting
  duplicate cursor or a cursor gap is reported as a failed ``record_integrity``
  check, because the remaining checks would then read an incomplete record.
* SWE-bench style batch summaries (``batches[].tasks[]`` with
  ``cayw_test_run_calls``), which only support the verification check.

Checks per session:

``verified_before_final``
    The final assistant answer must be preceded by a successful ``test.run`` or
    ``check.run``, and no mutating capability may run after the last successful
    verification.
``outcome_unknown_reconciled``
    Every ``outcome_unknown`` capability or tool result has a later
    ``capability_reconciled`` / ``reconciled`` record for the same identity.
``no_repeated_failures``
    The same call (name + exact arguments) must not fail ``--max-repeats``
    (default 3) times in a row without a success in between.

Output is pytest-like (``PASSED``/``FAILED``/``SKIPPED`` lines and a summary);
the exit status is 1 when any check failed and 2 on unreadable input.
"""

from __future__ import annotations

import argparse
import json
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Iterable

VERIFY = {"test.run", "check.run"}
MUTATING = {
    "fs.write", "fs.patch", "fs.mkdir", "fs.move", "fs.remove",
    "fs.prepare_change_batch", "fs.submit_change_batch", "fs.recover_change_batch",
    "format.run",
}


class InputError(Exception):
    pass


@dataclass
class Result:
    node: str
    check: str
    status: str  # PASSED, FAILED, SKIPPED
    detail: str = ""

    def line(self) -> str:
        text = f"{self.node}::{self.check} {self.status}"
        return f"{text} - {self.detail}" if self.detail else text


@dataclass
class Call:
    """One settled capability or tool call, in record order."""

    cursor: int
    name: str
    arguments: Any
    ok: bool
    unknown: bool = False
    identity: tuple = ()


@dataclass
class Session:
    session_id: str
    records: list[dict] = field(default_factory=list)


# ---------------------------------------------------------------- loading


def _records_from(value: Any) -> Iterable[dict]:
    if isinstance(value, dict):
        if "event" in value and "cursor" in value:
            yield value
        elif isinstance(value.get("events"), list):
            yield from _records_from(value["events"])
        else:
            raise InputError("JSON object is neither an EventRecord nor has an events list")
    elif isinstance(value, list):
        for item in value:
            yield from _records_from(item)
    else:
        raise InputError(f"unexpected JSON value {type(value).__name__}")


def load(path: Path) -> Any:
    text = path.read_text(encoding="utf-8")
    try:
        return json.loads(text)
    except json.JSONDecodeError:
        rows = []
        for number, line in enumerate(text.splitlines(), 1):
            if line.strip():
                try:
                    rows.append(json.loads(line))
                except json.JSONDecodeError as error:
                    raise InputError(f"{path}:{number}: invalid JSONL: {error}") from None
        return rows


def is_batch_summary(value: Any) -> bool:
    return isinstance(value, dict) and isinstance(value.get("batches"), list)


def sessions_from(value: Any) -> tuple[list[Session], list[Result]]:
    """Group records by session, order by cursor, report integrity problems."""
    by_session: dict[str, dict[int, dict]] = {}
    problems: dict[str, list[str]] = {}
    for record in _records_from(value):
        sid = record.get("session_id")
        cursor = record.get("cursor")
        if not isinstance(sid, str) or not isinstance(cursor, int):
            raise InputError("EventRecord without session_id/cursor")
        seen = by_session.setdefault(sid, {})
        if cursor in seen and seen[cursor] != record:
            problems.setdefault(sid, []).append(f"conflicting records at cursor {cursor}")
        seen.setdefault(cursor, record)
    sessions, results = [], []
    for sid, rows in by_session.items():
        cursors = sorted(rows)
        gaps = [f"{a}->{b}" for a, b in zip(cursors, cursors[1:]) if b != a + 1]
        issues = problems.get(sid, []) + ([f"cursor gaps {', '.join(gaps[:5])}"] if gaps else [])
        node = f"session[{sid[:8]}]"
        results.append(Result(node, "record_integrity", "FAILED" if issues else "PASSED", "; ".join(issues)))
        sessions.append(Session(sid, [rows[c] for c in cursors]))
    return sessions, results


# ---------------------------------------------------------------- extraction


def _process_ok(value: Any) -> bool:
    if isinstance(value, dict):
        if value.get("success") is False:
            return False
        code = value.get("exit_code")
        if code not in (None, 0):
            return False
    return True


def _tool_name(content: Any) -> list[dict]:
    return [c for c in content if isinstance(c, dict) and c.get("type") == "toolCall"] if isinstance(content, list) else []


def extract(session: Session):
    """Return (calls, final_cursor, unresolved_unknown) for one session."""
    calls: list[Call] = []
    final_cursor = None
    unknown: dict[tuple, int] = {}
    legacy_started: dict[str, dict] = {}
    for record in session.records:
        cursor = record["cursor"]
        event = record.get("event") or {}
        kind = event.get("type")
        if kind == "capability_settled":
            call = event.get("call") or {}
            key = call.get("key") or {}
            identity = ("capability", key.get("execution_id"), key.get("sequence"))
            outcome = call.get("outcome") or {}
            otype = outcome.get("type")
            is_unknown = otype == "outcome_unknown"
            ok = otype == "completed" and _process_ok(outcome.get("result"))
            calls.append(Call(cursor, call.get("name", "?"), call.get("arguments"), ok, is_unknown, identity))
            if is_unknown:
                unknown[identity] = cursor
        elif kind == "capability_reconciled":
            key = (event.get("call") or {}).get("key") or (event.get("reconciliation") or {}).get("key") or {}
            unknown.pop(("capability", key.get("execution_id"), key.get("sequence")), None)
        elif kind == "attempt_recovered":
            for call_id in event.get("unknown_call_ids") or []:
                unknown.setdefault(("tool", call_id), cursor)
            for call in event.get("capabilities") or []:
                if ((call.get("outcome") or {}).get("type")) == "outcome_unknown":
                    key = call.get("key") or {}
                    unknown.setdefault(("capability", key.get("execution_id"), key.get("sequence")), cursor)
        elif kind == "reconciled":
            call_id = (event.get("reconciliation") or {}).get("call_id")
            unknown.pop(("tool", call_id), None)
        elif kind == "host":
            # Protocol v1 records carried capability calls as host observations.
            data = event.get("data") or {}
            if event.get("kind") == "capability_started" and "id" in data:
                legacy_started[data["id"]] = data
            elif event.get("kind") == "capability_settled" and "id" in data:
                started = legacy_started.get(data["id"], {})
                result = data.get("result") or {}
                ok = result.get("ok") is True and _process_ok(result.get("value"))
                calls.append(Call(cursor, started.get("capability", "?"), started.get("arguments"), ok,
                                  False, ("legacy", data["id"])))
        elif kind == "agent":
            inner = event.get("event") or {}
            itype = inner.get("type")
            if itype == "tool_execution_end":
                call = inner.get("call") or {}
                result = inner.get("result") or {}
                identity = ("tool", call.get("id"))
                is_unknown = bool(result.get("outcome_unknown"))
                ok = not result.get("is_error") and not is_unknown and _process_ok(result.get("structured_content"))
                calls.append(Call(cursor, call.get("name", "?"), call.get("arguments"), ok, is_unknown, identity))
                if is_unknown:
                    unknown[identity] = cursor
            elif itype == "message_end":
                message = inner.get("message") or {}
                if message.get("role") == "assistant" and not _tool_name(message.get("content")):
                    final_cursor = cursor
    return calls, final_cursor, unknown


# ---------------------------------------------------------------- checks


def check_session(session: Session, max_repeats: int) -> list[Result]:
    node = f"session[{session.session_id[:8]}]"
    calls, final_cursor, unknown = extract(session)
    results = []

    if final_cursor is None:
        results.append(Result(node, "verified_before_final", "SKIPPED", "no final assistant answer recorded"))
    else:
        before = [c for c in calls if c.cursor < final_cursor]
        verified = [c for c in before if c.name in VERIFY and c.ok]
        if not verified:
            tried = sum(1 for c in before if c.name in VERIFY)
            results.append(Result(node, "verified_before_final", "FAILED",
                                  f"no successful test.run/check.run before final answer at cursor {final_cursor}"
                                  f" ({tried} verification call(s) attempted)"))
        else:
            last = verified[-1].cursor
            later = [c for c in before if c.cursor > last and c.name in MUTATING]
            if later:
                results.append(Result(node, "verified_before_final", "FAILED",
                                      f"{later[0].name} at cursor {later[0].cursor} ran after the last verification at {last}"))
            else:
                results.append(Result(node, "verified_before_final", "PASSED"))

    if unknown:
        detail = ", ".join(f"{'/'.join(str(p) for p in k[1:])}@{v}" for k, v in sorted(unknown.items(), key=lambda kv: kv[1]))
        results.append(Result(node, "outcome_unknown_reconciled", "FAILED", f"unreconciled: {detail}"))
    else:
        results.append(Result(node, "outcome_unknown_reconciled", "PASSED"))

    streak: dict[str, list[int]] = {}
    worst = None
    for call in calls:
        signature = call.name + " " + json.dumps(call.arguments, sort_keys=True)
        if call.ok:
            streak.pop(signature, None)
            continue
        cursors = streak.setdefault(signature, [])
        cursors.append(call.cursor)
        if len(cursors) >= max_repeats and (worst is None or len(cursors) > len(worst[1])):
            worst = (call.name, list(cursors))
    if worst:
        results.append(Result(node, "no_repeated_failures", "FAILED",
                              f"{worst[0]} failed {len(worst[1])}x in a row with identical arguments at cursors {worst[1]}"))
    else:
        results.append(Result(node, "no_repeated_failures", "PASSED"))
    return results


def check_batch_summary(value: dict) -> list[Result]:
    results = []
    for batch in value["batches"]:
        for task in batch.get("tasks", []):
            node = f"batch-{batch.get('batch')}/task-{task.get('number')}"
            calls = task.get("cayw_test_run_calls")
            if calls is None:
                results.append(Result(node, "verified_before_final", "SKIPPED", "no cayw_test_run_calls in record"))
            elif calls > 0:
                results.append(Result(node, "verified_before_final", "PASSED"))
            else:
                results.append(Result(node, "verified_before_final", "FAILED",
                                      f"task {task.get('cayw_task_state')} with 0 test.run calls"))
            for check in ("outcome_unknown_reconciled", "no_repeated_failures"):
                results.append(Result(node, check, "SKIPPED", "summary record has no event stream"))
    return results


def run(paths: list[Path], max_repeats: int = 3, out=sys.stdout) -> int:
    results: list[Result] = []
    for path in paths:
        value = load(path)
        if is_batch_summary(value):
            found = check_batch_summary(value)
        else:
            sessions, found = sessions_from(value)
            for session in sessions:
                found.extend(check_session(session, max_repeats))
        for result in found:
            result.node = f"{path.name}::{result.node}"
        results.extend(found)
    for result in results:
        print(result.line(), file=out)
    counts = {s: sum(r.status == s for r in results) for s in ("FAILED", "PASSED", "SKIPPED")}
    summary = ", ".join(f"{n} {s.lower()}" for s, n in counts.items() if n) or "no checks"
    print(f"{'=' * 20} {summary} {'=' * 20}", file=out)
    return 1 if counts["FAILED"] else 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("paths", nargs="+", type=Path, help="event JSONL/JSON files or batch summaries")
    parser.add_argument("--max-repeats", type=int, default=3,
                        help="identical consecutive failures that fail the check (default 3)")
    args = parser.parse_args(argv)
    if args.max_repeats < 2:
        parser.error("--max-repeats must be at least 2")
    try:
        return run(args.paths, args.max_repeats)
    except (InputError, OSError) as error:
        print(f"trace_check: error: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
