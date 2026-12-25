# SPDX-License-Identifier: GPL-3.0-or-later
"""Plays a scenario on the C health engine (netdata -W health-trace=DIR) and reads its trace."""

import json
import re
import subprocess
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


def play(agent, root, steps, alerts, conf=""):
    """Returns the path of the trace. steps: the lines of a scenario. alerts: file name -> text of an alert file.

    conf is added to the netdata.conf of the run.
    """
    for name in ("etc", "lib", "cache", "log", "run", "health.d"):
        (root / name).mkdir(parents=True, exist_ok=True)
    (root / "etc/netdata.conf").write_text(NETDATA_CONF.format(root=root) + conf)
    for name, text in alerts.items():
        (root / "health.d" / name).write_text(text, errors="surrogateescape")
    with open(root / "scenario.jsonl", "w") as out:
        for step in steps:
            out.write((step if isinstance(step, str) else json.dumps(step)).rstrip("\n") + "\n")

    with open(root / "agent.log", "w") as log:
        done = subprocess.run([agent, "-c", root / "etc/netdata.conf", "-W", f"health-trace={root}"],
                              stdout=log, stderr=log, timeout=600, env={"NETDATA_RUN_DIR": str(root / "run"), "TZ": "UTC"})
    if done.returncode != 0:
        tail = "".join(open(root / "agent.log").readlines()[-20:])
        raise RuntimeError(f"the driver ended with status {done.returncode}\n{tail}")
    return root / "trace.jsonl"


def compare(health_check, trace):
    """Runs the Rust engine on a trace of the C engine. Returns how many answers were the same."""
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
