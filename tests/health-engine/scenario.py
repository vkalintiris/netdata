# SPDX-License-Identifier: GPL-3.0-or-later
"""Plays a scenario on the health engine (netdata -W health-trace=DIR) and reads its trace."""

import itertools
import json
import re
import signal
import subprocess
import time
from pathlib import Path

STOCK_ALERTS = Path(__file__).resolve().parents[2] / "src/health/health.d"

NETDATA_CONF = """
[directories]
    config = {root}/etc
    stock config = {root}/etc
    lib = {root}/lib
    cache = {root}/cache
    log = {root}/log
"""


def run(command, killed_when, **more):
    """Runs a program to its end, or until it is to be killed. Returns its status."""
    with subprocess.Popen(command, **more) as process:
        try:
            while killed_when and process.poll() is None:
                if killed_when():
                    process.kill()
                    break
                time.sleep(0.001)
            return process.wait(timeout=600)
        except BaseException:
            process.kill()
            raise


def play(agent, root, steps, alerts, conf="", engine="rust", rules=None, killed_when=None):
    """Returns the path of the trace. engine: "rust", or "c" for an Agent that has it. steps: the lines of a scenario.
    alerts: file name -> text of an alert file. rules: the same for the files of alerts.d.

    conf is added to the netdata.conf of the run. killed_when: a function that is asked again and again, and says when to kill the Agent; then the end of
    the trace is missing.
    """
    for name in ("etc", "lib", "cache", "log", "run", "health.d", "alerts.d"):
        (root / name).mkdir(parents=True, exist_ok=True)
    (root / "etc/netdata.conf").write_text(
        NETDATA_CONF.format(root=root) + conf + ("\n[health]\n    engine = c\n" if engine == "c" else ""))
    for name, text in alerts.items():
        (root / "health.d" / name).write_text(text, errors="surrogateescape")
    for name, text in (rules or {}).items():
        (root / "alerts.d" / name).write_text(text)
    # a payload may have bytes that are no UTF-8
    with open(root / "scenario.jsonl", "w", encoding="utf-8", errors="surrogateescape") as out:
        for step in steps:
            out.write((step if isinstance(step, str) else json.dumps(step, ensure_ascii=False)).rstrip("\n") + "\n")

    with open(root / "agent.log", "w") as log:
        status = run([agent, "-c", root / "etc/netdata.conf", "-W", f"health-trace={root}"], killed_when,
                     stdout=log, stderr=log, cwd=root, env={"NETDATA_RUN_DIR": str(root / "run"), "TZ": "UTC"})
    lines = open(root / "agent.log", errors="replace").readlines()
    if killed_when and status == -signal.SIGKILL:
        return root / "trace.jsonl"
    if status != 0:
        raise RuntimeError(f"the driver ended with status {status}\n{''.join(lines[-20:])}")
    if f"alert engine: {engine}\n" not in lines:
        raise RuntimeError(f"the driver did not use the {engine} engine; does {agent} have it?")
    trace = root / "trace.jsonl"
    if engine == "c":
        # /api/v1/variable leaves records of an alert that does not exist, with the number 0
        lines = trace.read_bytes().splitlines(keepends=True)
        trace.write_bytes(b"".join(line for line in lines if not line.startswith(b'{"r":"var","a":3294967296,')))
    return trace


def assert_same(c, rust):
    """Both engines have to leave the same trace, byte for byte."""
    with open(c, "rb") as c_lines, open(rust, "rb") as rust_lines:
        for number, (expected, got) in enumerate(itertools.zip_longest(c_lines, rust_lines), 1):
            assert expected == got, f"line {number} of {rust}\n{expected}\n{got}"


def compare(health_check, trace):
    """Runs the Rust engine alone on the input in a trace. Returns how many answers were the same."""
    result = subprocess.run([health_check, trace], capture_output=True, text=True, timeout=600)
    assert result.returncode == 0, result.stdout[-4000:] + result.stderr[-4000:]
    return int(re.search(r"(\d+) compared", result.stdout)[1])


def records(trace, *kinds):
    """The records of a trace, one at a time; only the given kinds if any."""
    with open(trace) as lines:
        for line in lines:
            record = json.loads(line)
            if not kinds or record["r"] in kinds:
                yield record


def transitions(trace):
    """(alert name, chart, from, to, time) of each transition."""
    names = {}
    for entry in records(trace, "entry"):
        if "name" in entry:
            names[entry["a"]] = entry["name"], entry["chart"]
        yield (*names[entry["a"]], entry["from"], entry["to"], entry["when"])


def stock(*files):
    return {name: (STOCK_ALERTS / name).read_text() for name in files}
