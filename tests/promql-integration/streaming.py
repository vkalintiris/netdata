# SPDX-License-Identifier: GPL-3.0-or-later
"""A child streams to a parent, and the parent knows that the charts of both go on.

A chart goes on when a sample arrived a short time ago. Then its value has not ended a few seconds after its last sample.
The three places where samples arrive are the collectors of an Agent, the live samples of a child, and the end of a
replication. For the last one, the child has a chart that gets its next sample only some seconds later.
"""
import json
import os
import socket
import subprocess
import time
import uuid

import live

SLOW = 5                                  # the interval of the slow chart
CONNECT_AFTER = 20                        # the child connects 10 to 25 seconds after its start
READY_SECONDS = 90
SILENCE_SECONDS = 35                      # the fast chart ends in this time when it gets no sample
PLUGIN = f"""#!/bin/sh
echo "CHART lives.fast '' fast x x lives.fast line 1 1
DIMENSION d
CHART lives.slow '' slow x x lives.slow line 1 {SLOW}
DIMENSION d"
n=0
while :; do
    printf 'BEGIN lives.fast\\nSET d = 1\\nEND\\n'
    [ $((n % {SLOW})) = 0 ] && printf 'BEGIN lives.slow\\nSET d = 1\\nEND\\n'
    n=$((n + 1))
    sleep 1
done
"""


def free_port():
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


def prepare(root, name, port, stream):
    root.mkdir()
    for directory in ["config", "stock", "cache", "lib", "log", "web", "plugins"]:
        (root / directory).mkdir()
    live.configuration(root, "gorilla")
    path = root / "config/netdata.conf"
    text = path.read_text()
    for old, new in [("promql-fixture-main", name), ("127.0.0.1:0", f"127.0.0.1:{port}"),
                     ("[stream]\n    enabled = no\n", ""),
                     ("[web]\n", "[web]\n    allow streaming from = localhost 127.0.0.1\n")]:
        if old not in text:
            raise RuntimeError(f"the configuration has no {old!r}")
        text = text.replace(old, new)
    # The section of the plugins is the last one.
    path.write_text(text + "    lives = yes\n")
    (root / "config/stream.conf").write_text(stream)
    plugin = root / "plugins/lives.plugin"
    plugin.write_text(PLUGIN)
    plugin.chmod(0o755)


def start(binary, root, runtime):
    environment = {key: value for key, value in os.environ.items() if not key.startswith("NETDATA_")}
    environment.update(DO_NOT_TRACK="1", NETDATA_RUN_DIR=str(runtime), NETDATA_PIPENAME=str(runtime / live.PIPE_NAME))
    with (root / "agent.stdout").open("wb") as stdout, (root / "agent.stderr").open("wb") as stderr:
        return subprocess.Popen([str(binary), "-D", "-c", "config/netdata.conf"], cwd=root, env=environment,
                                stdout=stdout, stderr=stderr)


def last_sample(port, host, chart, at):
    """The time of the present sample of a chart at `at`, or None."""
    query = f'timestamp(lives_{chart}{{netdata_host_name="{host}"}})'
    try:
        _, body = live.request(port, live.target("query", {"query": query, "time": at}))
        rows = json.loads(body)["data"]["result"]
    except (OSError, ValueError, KeyError):
        return None
    return float(rows[0]["value"][1]) if rows else None


def goes_on(port, host, chart, interval, process):
    """Wait for the first sample, and ask at once for a time after the one at which the value of a chart ends."""
    deadline = time.monotonic() + READY_SECONDS
    while (last := last_sample(port, host, chart, time.time())) is None:
        if process.poll() is not None:
            raise RuntimeError(f"the Agent of {host} exited: {process.returncode}")
        if time.monotonic() > deadline:
            raise RuntimeError(f"{host} has no {chart} chart")
        time.sleep(0.1)
    if last_sample(port, host, chart, last + interval + 2) is None:
        raise RuntimeError(f"the {chart} chart of {host} has ended after its sample of {last}")


def check(binary, directory, runtimes):
    key, ports = str(uuid.uuid4()), {"parent": free_port(), "child": free_port()}
    prepare(directory / "parent", "parent", ports["parent"], f"[{key}]\n    type = api\n    enabled = yes\n")
    prepare(directory / "child", "child", ports["child"],
            f"[stream]\n    enabled = yes\n    destination = 127.0.0.1:{ports['parent']}\n    api key = {key}\n"
            f"    reconnect delay = {CONNECT_AFTER}\n")
    processes = {}
    try:
        for name, runtime in zip(ports, runtimes):
            processes[name] = start(binary, directory / name, runtime)
            goes_on(ports[name], name, "fast", 1, processes[name])
        for chart, interval in [("slow", SLOW), ("fast", 1)]:
            goes_on(ports["parent"], "child", chart, interval, processes["child"])
        # Until now, the end of the replication can be what keeps the chart.
        time.sleep(SILENCE_SECONDS)
        goes_on(ports["parent"], "child", "fast", 1, processes["child"])
    finally:
        for name, process in processes.items():
            live.end(process, ports[name], {}, live.EXIT_SECONDS)
