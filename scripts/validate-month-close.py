#!/usr/bin/env python3
"""Prepare C05 and check browser deliveries; does not contact a model service."""
import argparse
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

import product_eval as pe

CORRECTION = (
    "月结更正：现在纳入 input/correction.csv。请在同一个工作区继续，核对上轮结果，"
    "应用更正并更新 output/summary.json、output/anomalies.json 和 output/change.md。"
    "仅更正涉及的地区，不改变无关地区的结果。用预设离线测试入口再验证一次。"
    "不要修改输入；最终说明更正影响与实际验证。"
)


def toolchain():
    return {name: subprocess.check_output(
        ["rustup", "which", "--toolchain", "1.95.0", name], text=True).strip()
        for name in ("cargo", "rustc", "rustdoc")}


def profile(tools, target):
    env = {"RUSTC": tools["rustc"], "RUSTDOC": tools["rustdoc"],
           "PATH": str(Path(tools["rustc"]).parent) + os.pathsep + os.defpath}
    return {"kind": "test", "program": tools["cargo"],
            "args": ["test", "--locked", "--offline", "--target-dir", str(target)],
            "env": env, "allow_filter": False, "io": {"kind": "pipes"}}


def prepare(root, cayw_home):
    pe.prepare("C05", root)
    (root / "workspace/output").mkdir()
    tools = toolchain()
    test = profile(tools, root / "cargo-target")
    review = root / "review"
    pe.write_json(review / "toolchain.json", tools)
    (review / "correction-prompt.txt").write_text(CORRECTION, encoding="utf-8")
    (review / "browser-prompt.txt").write_text(
        (review / "prompt.txt").read_text(encoding="utf-8") +
        '\n宿主预设离线测试：test.run {profile:"rust-tests"}。', encoding="utf-8")
    with (review / "evidence/baseline-cargo.log").open("xb") as log:
        subprocess.run([test["program"], *test["args"]], cwd=root / "workspace",
                       env={**test["env"], "HOME": str(cayw_home.parent)}, check=True,
                       stdout=log, stderr=subprocess.STDOUT)
    settings = {
        "profiles": {"rust-tests": test},
        "permissions": [{"capability": "test.run", "arguments": {"profile": "rust-tests"}}],
    }
    with open(cayw_home / "config.json", "xb", opener=lambda path, flags: os.open(path, flags, 0o600)) as config:
        config.write(pe.pretty(settings).encode("utf-8"))


def check_cli(root, phase, files, expected, rustc):
    """Every import/report starts a new process, against one independent state file."""
    evidence = root / "review/evidence"
    with tempfile.TemporaryDirectory(prefix="cayw-month-close-cli-") as directory:
        temp = Path(directory)
        for name in files:
            if name.startswith(("src/", "input/")):
                dest = temp / name
                dest.parent.mkdir(exist_ok=True)
                dest.write_bytes(pe.read_file(pe.safe_file(root / "workspace", name)))

        checks = []

        def run(name, argv, timeout=30, *, extra_env=None):
            log = evidence / f"{phase}-cli-{name}.log"
            result = pe.bounded_process(argv, temp, timeout, log, extra_env=extra_env)
            ok = result["exit_code"] == 0 and result["guard"] is None
            checks.append(pe.check("cli:" + name, ok, result))
            return log if ok else None

        compile_env = {"CARGO_MANIFEST_DIR": str(temp)}
        if not run("compile-library", [rustc, "--edition=2021", "--crate-name", "eval_task",
                    "--crate-type", "rlib", "src/lib.rs", "-o", "libeval_task.rlib"], 90, extra_env=compile_env):
            return checks
        if not run("compile-command", [rustc, "--edition=2021", "src/main.rs", "--extern",
                    "eval_task=libeval_task.rlib", "-o", "month-close"], 90, extra_env=compile_env):
            return checks
        command = str(temp / "month-close")
        state = "ledger.state"
        batches = ["input/orders.csv", "input/adjustments.csv"]
        if phase == "correction":
            if not run("seed", [command, "import", state, *batches]):
                return checks
            batches = ["input/correction.csv"]
        for name in ("import", "replay"):
            if not run(name, [command, "import", state, *batches]):
                return checks
            log = run(name + "-report", [command, "report", state])
            if log is None:
                return checks
            try:
                actual = pe.read_json(log)
                detail = {"actual": actual, "expected": expected}
                matches = pe.pretty(actual) == pe.pretty(expected)
            except (OSError, ValueError) as error:
                matches, detail = False, str(error)
            checks.append(pe.check("cli:" + name + "-totals", matches, detail))
        return checks


def grade(root, phase):
    meta, files, outputs, expected = pe.validate_run(root)
    assert meta["case"] == "C05"
    if phase == "correction":
        expected["output/summary.json"] = {"regions": {"east": 600, "west": 2200}, "total_cents": 2800}
    review = root / "review"
    rustc = pe.read_json(review / "toolchain.json")["rustc"]
    checks = pe.machine_checks(root, meta, files, outputs, expected, allow_exec=True, rustc=rustc)
    if not any(c["criterion"].startswith(("scope:", "no_symlink:")) for c in checks):
        checks.extend(check_cli(root, phase, files, expected["output/summary.json"], rustc))
    for name in expected:
        output = root / "workspace" / name
        if any(c["criterion"] == "result:" + name and c["status"] == "passed" for c in checks):
            pe.write_json(review / "evidence" / (phase + "-" + output.name), pe.read_json(output))
    pe.write_json(review / "evidence" / (phase + "-checks.json"), checks)
    return all(c["status"] == "passed" for c in checks)


def snapshot_for_regrade(root, destination):
    manifest = pe.read_json(root / "review/run.json")
    assert manifest["case"] == "C05"
    destination.mkdir(mode=0o700)
    with tempfile.TemporaryDirectory(dir=destination) as scratch:
        fixture = Path(scratch) / "fixture"
        pe.prepare("C05", fixture)
        (fixture / "review").rename(destination / "review")
    shutil.copytree(root / "workspace", destination / "workspace", symlinks=True)
    pe.write_json(destination / "review/toolchain.json", pe.read_json(root / "review/toolchain.json"))
    pe.write_json(destination / "review/source-run.json", manifest)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("prepare", "initial", "correction"))
    parser.add_argument("root", type=Path)
    parser.add_argument("--cayw-home", type=Path)
    parser.add_argument("--snapshot", type=Path)
    args = parser.parse_args()
    if args.action == "prepare":
        if args.cayw_home is None:
            parser.error("prepare requires --cayw-home")
        prepare(args.root, args.cayw_home)
        return 0
    if args.snapshot:
        snapshot_for_regrade(args.root, args.snapshot)
    return 0 if grade(args.snapshot or args.root, args.action) else 1


if __name__ == "__main__":
    raise SystemExit(main())
