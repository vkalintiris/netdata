# SPDX-License-Identifier: GPL-3.0-or-later
"""The rules of alerts.d in the Agent: which data they see, which chart and node an alert has, files, and what ends an alert.

What a rule means is tested in src/crates/alert-rules.
"""

import json
import random
import subprocess
from pathlib import Path

import pytest

import scenario

BY_NODE = "netdata_host_id, netdata_host_name"

USAGE = f"""
groups:
  - name: disks
    interval: 10s
    rules:
      - alert: disk_usage
        expr: max by ({BY_NODE}, mount_point) (context_disk{{netdata_dimension_name="used"}})
        warning: {{above: 80, clear: 70}}
        critical: {{above: 90, clear: 80}}
        unit: "%"
        notify: sysadmin
        annotations:
          summary: "Disk {{{{ $labels.mount_point }}}} is {{{{ $value }}}}% full"
"""


def chart(id, mount, **more):
    return {"do": "chart", "id": id, "context": "context.disk", "dims": [{"id": "used"}],
            "labels": {"mount_point": mount}, **more}


def run(seconds, values):
    return {"do": "run", "n": seconds, "set": {id: {"used": value} for id, value in values.items()}}


@pytest.fixture
def rules(request, tmp_path):
    """Plays steps with the rules of one file. One run is enough: these rules do not depend on the engine of health.d."""
    agent = request.config.getoption("--agent")
    if not agent:
        pytest.skip("no --agent given")

    def go(steps, text=USAGE, alerts=None):
        return scenario.play(Path(agent).resolve(), tmp_path, [{"do": "start"}, *steps], alerts or {}, engine="rust",
                             rules={"a.yaml": text})

    return go


def changes(trace):
    """(name, node, chart, from, to, because) of each change."""
    return [(r["name"], r.get("node"), r["chart"], r["from"], r["to"], r["because"]) for r in scenario.records(trace, "alert_rule")]


def problems(trace):
    return [r["text"] for r in scenario.records(trace, "alert_rule_problem")]


def test_levels_and_the_chart_of_an_alert(rules):
    trace = rules([chart("disk.root", "/"), chart("disk.data", "/data"),
                   run(60, {"disk.root": 10, "disk.data": 85}), run(60, {"disk.root": 10, "disk.data": 95}),
                   run(60, {"disk.root": 10, "disk.data": 60})])
    all = list(scenario.records(trace, "alert_rule"))
    assert [(r["chart"], r["context"], r["from"], r["to"], r["value"]) for r in all] == [
        ("disk.data", "context.disk", "clear", "warning", 85),
        ("disk.data", "context.disk", "warning", "critical", 95),
        ("disk.data", "context.disk", "critical", "clear", 60)]
    assert all[1]["summary"] == "Disk /data is 95% full"
    assert (all[1]["unit"], all[1]["recipient"], all[1]["old_value"], all[1]["duration"]) == ("%", "sysadmin", 85, 60)
    assert len({r["a"] for r in all}) == 1


def test_each_node_has_its_own_alerts(rules):
    trace = rules([{"do": "node", "node": "web"}, chart("disk.root", "/"), chart("disk.root", "/", node="web"),
                   run(60, {"disk.root": 85, "web:disk.root": 95})])
    assert sorted(changes(trace), key=str) == [
        ("disk_usage", "web", "disk.root", "clear", "critical", ""),
        ("disk_usage", None, "disk.root", "clear", "warning", "")]


def test_an_alert_over_all_nodes(rules):
    text = """
groups:
  - name: all
    interval: 10s
    rules: [{alert: all_disks, expr: sum(context_disk), warning: {above: 100}}]
"""
    trace = rules([{"do": "node", "node": "web"}, chart("disk.root", "/"), chart("disk.root", "/", node="web"),
                   run(60, {"disk.root": 45, "web:disk.root": 65})], text)
    assert changes(trace) == [("all_disks", None, "nodes", "clear", "warning", "")]


def test_silent_data_keeps_the_level_and_a_removed_chart_ends_it(rules):
    before = [chart("disk.root", "/"), chart("disk.data", "/data"), run(600, {"disk.root": 10, "disk.data": 95})]
    silent = rules([*before, run(1200, {"disk.root": 10})])
    assert [change[4] for change in changes(silent)] == ["critical"]
    trace = rules([*before, {"do": "obsolete", "chart": "disk.data"}, run(280, {"disk.root": 10})])
    assert [change[4] for change in changes(trace)] == ["critical"]
    trace = rules([*before, {"do": "obsolete", "chart": "disk.data"}, run(330, {"disk.root": 10})])
    assert changes(trace)[1:] == [("disk_usage", None, "disk.data", "critical", "clear", ", because what it watched is gone")]


def test_a_name_that_health_d_has(rules):
    old = {"a.conf": "template: disk_usage\n on: context.disk\n calc: $used\n every: 10s\n warn: $this > 200\n"}
    before = [chart("disk.root", "/"), run(60, {"disk.root": 95})]
    trace = rules(before, alerts=old)
    assert changes(trace) == []
    assert problems(trace) == [
        "alerts.d/a.yaml: the alert disk_usage does not run, because health.d has an alert with this name. Switch that one off, or "
        "take another name"]
    trace = rules([*before, {"do": "switch", "alert": "disk_usage", "on": 0}, run(20, {"disk.root": 95})], alerts=old)
    assert [change[4] for change in changes(trace)] == ["critical"]


def test_files_that_change(rules):
    def write(text):
        return [{"do": "file", "in": "alerts.d", "name": "a.yaml", "text": text}, {"do": "reload"}, run(60, {"disk.root": 85})]

    trace = rules([chart("disk.root", "/"), run(60, {"disk.root": 85}),
                   *write("groups: ["), *write(USAGE.replace("above: 80, clear: 70", "above: 88")), *write("groups: []"), *write(USAGE)])
    assert [(change[3], change[4], change[5]) for change in changes(trace)] == [
        ("clear", "warning", ""), ("warning", "clear", ", because its rule was changed"), ("clear", "warning", "")]
    broken, used = problems(trace)
    assert broken.startswith("alerts.d/a.yaml:2:") and used == "alerts.d/a.yaml: its last correct version is still in use"


def test_a_query_that_fails_is_told_once(rules):
    text = """
groups:
  - name: g
    interval: 10s
    rules: [{alert: twice, expr: context_disk * on () context_disk, warning: {above: 1}}]
"""
    trace = rules([chart("disk.root", "/"), chart("disk.data", "/data"), run(100, {"disk.root": 5, "disk.data": 5})], text)
    assert len(problems(trace)) == 1 and problems(trace)[0].startswith("the alert twice: ")


def test_sleep_and_a_clock_that_goes_back(rules):
    held = USAGE.replace("        unit:", "        for: 5m\n        unit:")
    before = [chart("disk.root", "/"), run(120, {"disk.root": 95})]
    trace = rules([*before, {"do": "suspend", "seconds": 7200}, run(200, {"disk.root": 95})], held)
    assert changes(trace) == []
    trace = rules([*before, {"do": "suspend", "seconds": 7200}, run(400, {"disk.root": 95})], held)
    assert [change[4] for change in changes(trace)] == ["critical"]
    trace = rules([*before, {"do": "suspend", "seconds": -7200}, run(60, {"disk.root": 95})],
                  USAGE.replace("        unit:", "        no_data: clear\n        unit:"))
    assert [change[4] for change in changes(trace)] == ["critical", "clear"]  # nothing is stored for these times again


def random_run(rng):
    """Rules over charts whose values walk and stop, on two nodes."""
    ids = [f"{node}disk.{name}" for node in ("", "web:") for name in ("root", "data", "home")]
    steps = [{"do": "node", "node": "web"}]
    for id in ids:
        node, name = id.rpartition(":")[::2]
        steps.append(chart(name, "/" + name, every=rng.choice((1, 1, 5)), **({"node": node} if node else {})))
    texts = []
    for number in range(rng.randint(1, 4)):
        by = rng.choice((BY_NODE, f"{BY_NODE}, mount_point", "mount_point"))
        inner = rng.choice(("context_disk", "avg_over_time(context_disk[1m])", "max_over_time(context_disk[30s])", "context_disk > 20"))
        low = rng.randint(20, 80)
        limits = rng.choice((f"warning: {{above: {low}}}", f"warning: {{above: {low}, clear: {low - 10}}}, critical: {{above: {low + 15}}}"))
        more = rng.choice(("", ", for: 30s", ", keep_firing_for: 40s", ", no_data: clear", ", no_data: {critical: 1m}", ", every: 7s"))
        if ">" in inner:
            more = ", no_data: clear"
        aggregate = rng.choice(("sum", "max", "min"))
        texts.append(f"{{alert: rule{number}, expr: '{aggregate} by ({by}) ({inner})', {limits}{more}}}")
    rules = f"groups: [{{name: g, interval: {rng.choice(('1s', '10s', '15s'))}, rules: [{', '.join(texts)}]}}]"
    for _ in range(rng.randint(3, 12)):
        values = {id: [rng.randint(0, 100) for _ in range(rng.randint(1, 4))] for id in ids if rng.random() < 0.8}
        steps.append(run(rng.randint(5, 150), values))
    return steps, rules


@pytest.mark.parametrize("number", range(12))
def test_the_agent_decides_as_the_engine_alone(request, rules, number):
    """The engine without an Agent gets the answers of the same queries at the same times, and has to tell the same."""
    program = request.config.getoption("--alert-replay")
    if not program:
        pytest.skip("no --alert-replay given")

    def replay(steps):
        lines = "".join(json.dumps(step) + "\n" for step in steps)
        done = subprocess.run([Path(program).resolve()], input=lines, capture_output=True, text=True, check=True)
        return [json.loads(line) for line in done.stdout.splitlines()]

    steps, text = random_run(random.Random(request.config.getoption("--seed") * 1000 + number))
    queries = sorted({query for each in replay([{"do": "queries", "text": text}])[0]["queries"] for query in each})
    trace = rules([steps[0], {"do": "promql", "queries": queries}, *steps[1:]], text)

    script, times = [{"do": "rules", "files": [["a.yaml", text]]}], []
    for r in scenario.records(trace, "promql"):
        at = r["now"] * 1000
        series = [{"labels": row["metric"], "samples": [[at, f"{float(row['value'][1]):.15g}"]]} for row in r["answer"]["data"]["result"]]
        script.append({"do": "rows", "query": queries[r["query"]], "times": [at], "series": series})
        if not times or times[-1] != at:
            times.append(at)
    script += [{"do": "run", "at": at} for at in times]
    expected = [(at // 1000, m["labels"]["alertname"], m["from"], m["to"], float(m["value"]))
                for at, answer in zip(times, replay(script)[-len(times):]) for m in answer["messages"]]
    got = [(r["now"], r["name"], r["from"], r["to"], float(r["value"])) for r in scenario.records(trace, "alert_rule")]
    assert got == expected
