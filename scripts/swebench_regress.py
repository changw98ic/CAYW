#!/usr/bin/env python3
"""Fixed five-task SWE-bench Pro regression set for CAYW harness changes.

Sub-commands (all offline unless stated):

``select``   Rebuild ``scripts/swebench/regression-set.json`` from the recorded
             batch summary. The five task numbers are fixed in ``FIXED_TASKS``.
``plan``     Print the run plan (instances, images, base commits). Always a
             dry run: nothing is started and no model is called.
``run``      Execute the plan through an external driver command. It refuses to
             start unless ``--allow-model-calls`` is given, because every task
             is a real, billed model run that needs the owner's explicit
             authorization each time. The driver is not part of this repository
             (batches 1-3 used an out-of-repo WebUI RPC driver plus the official
             verifier); it must write one result JSON per task in the
             batch-summary task schema.
``compare``  Compare two result files (batch-summary schema or a ``run``
             output) task by task and exit 1 on any regression.
"""

from __future__ import annotations

import argparse
import json
import shlex
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SOURCE = ROOT / "docs" / "validation" / "swe-bench-pro-v2-sol-batches-01-03.json"
SET_FILE = ROOT / "scripts" / "swebench" / "regression-set.json"

# One task per upstream repository family plus a second flipt task with a large
# required-test count. Excluded on purpose: 5 (114 tests, slow), 7 (original
# process exited with unknown cause), 9 (verifier toolchain crash, re-graded),
# 10 (empty patch).
FIXED_TASKS = (1, 3, 12, 14, 15)
TASK_FIELDS = ("number", "instance_id", "repo", "language", "base_commit", "image", "image_id",
               "official_hard", "tests_required")
BASELINE_FIELDS = ("state", "tests_passed", "cayw_test_run_calls", "patch_sha256")


class RegressError(Exception):
    pass


def load_json(path: Path):
    try:
        return json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        raise RegressError(f"cannot read {path}: {error}") from None


def tasks_by_number(summary: dict) -> dict[int, dict]:
    out = {}
    for batch in summary.get("batches", []):
        for task in batch.get("tasks", []):
            out[task["number"]] = task
    return out


def build_set(summary: dict) -> dict:
    tasks = tasks_by_number(summary)
    missing = [n for n in FIXED_TASKS if n not in tasks]
    if missing:
        raise RegressError(f"source record lacks tasks {missing}")
    return {
        "source": str(SOURCE.relative_to(ROOT)),
        "dataset": summary["dataset"],
        "verifier_revision": summary["verifier_revision"],
        "baseline_model": summary["model"],
        "baseline_cayw_source": summary["cayw_source_baseline"],
        "tasks": [
            {**{k: tasks[n][k] for k in TASK_FIELDS},
             "baseline": {k: tasks[n].get(k) for k in BASELINE_FIELDS}}
            for n in FIXED_TASKS
        ],
    }


def results_of(value: dict) -> dict[str, dict]:
    """Map instance_id -> result from a batch summary or a run output."""
    if "batches" in value:
        rows = [t for t in tasks_by_number(value).values()]
    elif "results" in value:
        rows = value["results"]
    else:
        raise RegressError("expected a batch summary (batches) or run output (results)")
    return {row["instance_id"]: row for row in rows}


def compare(baseline: dict, candidate: dict, instances: list[str]) -> tuple[list[str], int]:
    lines, regressions = [], 0
    base, cand = results_of(baseline), results_of(candidate)
    for instance in instances:
        b, c = base.get(instance), cand.get(instance)
        short = instance.split("__", 1)[-1][:48]
        if b is None or c is None:
            lines.append(f"{short} MISSING - {'baseline' if b is None else 'candidate'} has no result")
            regressions += 1
            continue
        problems = []
        if b.get("state") == "resolved" and c.get("state") != "resolved":
            problems.append(f"state {b.get('state')} -> {c.get('state')}")
        bp, cp = b.get("tests_passed") or 0, c.get("tests_passed") or 0
        if cp < bp:
            problems.append(f"tests_passed {bp} -> {cp}")
        bt, ct = b.get("cayw_test_run_calls"), c.get("cayw_test_run_calls")
        if bt and ct is not None and ct == 0:
            problems.append(f"test.run calls {bt} -> 0")
        if problems:
            regressions += 1
            lines.append(f"{short} REGRESSED - {'; '.join(problems)}")
        else:
            note = f"tests {bp}->{cp}, test.run {bt}->{ct}"
            lines.append(f"{short} OK - {note}")
    return lines, regressions


def plan_lines(regression_set: dict) -> list[str]:
    lines = [f"dataset {regression_set['dataset']['revision']} verifier {regression_set['verifier_revision']}"]
    for task in regression_set["tasks"]:
        lines.append(f"task {task['number']:>2} {task['instance_id']} base={task['base_commit'][:12]} "
                     f"image_id={task['image_id'][:19]} tests_required={task['tests_required']}")
    return lines


def cmd_select(args) -> int:
    built = build_set(load_json(args.source))
    text = json.dumps(built, indent=2, ensure_ascii=False) + "\n"
    if args.check:
        current = Path(args.output).read_text(encoding="utf-8") if Path(args.output).exists() else ""
        if current != text:
            print(f"{args.output} is stale; run: python3 scripts/swebench_regress.py select", file=sys.stderr)
            return 1
        print(f"{args.output} matches {args.source}")
        return 0
    Path(args.output).write_text(text, encoding="utf-8")
    print(f"wrote {args.output} ({len(built['tasks'])} tasks)")
    return 0


def cmd_plan(args) -> int:
    for line in plan_lines(load_json(args.set)):
        print(line)
    print("dry run: no task started, no model called")
    return 0


def cmd_run(args) -> int:
    regression_set = load_json(args.set)
    for line in plan_lines(regression_set):
        print(line)
    if not args.allow_model_calls:
        print("refusing to run: pass --allow-model-calls only after the owner authorized these real model runs",
              file=sys.stderr)
        return 3
    if not args.driver:
        print("refusing to run: --driver is required (the run driver is not part of this repository)",
              file=sys.stderr)
        return 3
    out_dir = Path(args.out)
    out_dir.mkdir(parents=True, exist_ok=True)
    results = []
    for task in regression_set["tasks"]:
        result_path = out_dir / f"{task['number']}.json"
        command = args.driver.format(instance_id=shlex.quote(task["instance_id"]),
                                     base_commit=task["base_commit"], image=shlex.quote(task["image"]),
                                     result=shlex.quote(str(result_path)))
        print(f"+ {command}", flush=True)
        status = subprocess.run(command, shell=True, check=False).returncode
        if status != 0 or not result_path.exists():
            results.append({"instance_id": task["instance_id"], "state": "driver_failed",
                            "driver_exit": status})
            continue
        results.append(load_json(result_path))
    (out_dir / "results.json").write_text(json.dumps({"results": results}, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {out_dir / 'results.json'}")
    return 0


def cmd_compare(args) -> int:
    regression_set = load_json(args.set)
    instances = [t["instance_id"] for t in regression_set["tasks"]]
    lines, regressions = compare(load_json(args.baseline), load_json(args.candidate), instances)
    for line in lines:
        print(line)
    print(f"{'=' * 10} {len(instances) - regressions} ok, {regressions} regressed {'=' * 10}")
    return 1 if regressions else 0


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="command", required=True)
    p = sub.add_parser("select")
    p.add_argument("--source", type=Path, default=SOURCE)
    p.add_argument("--output", type=Path, default=SET_FILE)
    p.add_argument("--check", action="store_true", help="fail if the committed set is stale")
    p.set_defaults(func=cmd_select)
    p = sub.add_parser("plan")
    p.add_argument("--set", type=Path, default=SET_FILE)
    p.set_defaults(func=cmd_plan)
    p = sub.add_parser("run")
    p.add_argument("--set", type=Path, default=SET_FILE)
    p.add_argument("--allow-model-calls", action="store_true")
    p.add_argument("--driver", help="command template with {instance_id} {base_commit} {image} {result}")
    p.add_argument("--out", type=Path, default=Path("swebench-regression-results"))
    p.set_defaults(func=cmd_run)
    p = sub.add_parser("compare")
    p.add_argument("baseline", type=Path)
    p.add_argument("candidate", type=Path)
    p.add_argument("--set", type=Path, default=SET_FILE)
    p.set_defaults(func=cmd_compare)
    args = parser.parse_args(argv)
    try:
        return args.func(args)
    except RegressError as error:
        print(f"swebench_regress: error: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
