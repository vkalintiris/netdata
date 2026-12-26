# SPDX-License-Identifier: GPL-3.0-or-later
"""The rules of alerts.d in the Agent: which data they see, which chart and node an alert has, files, and what ends an alert.

What a rule means is tested in src/crates/alert-rules.
"""

import itertools
import json
import random
import sqlite3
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

    stories = itertools.count()

    def go(steps, text=USAGE, alerts=None, start={}, root=None, pause=0):
        """Without `root`, the Agent knows nothing of the story before."""
        root = root or tmp_path / f"story{next(stories)}"
        return scenario.play(Path(agent).resolve(), root, [{"do": "start", **start}, *steps], alerts or {}, engine="rust",
                             conf=f"\n[health]\n    postpone alarms during hibernation for = {pause}\n", rules={"a.yaml": text})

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
    trace = rules([*before, {"do": "suspend", "seconds": 7200}, run(350, {"disk.root": 95})], held, pause=60)
    assert changes(trace) == []
    trace = rules([*before, {"do": "suspend", "seconds": 7200}, run(400, {"disk.root": 95})], held, pause=60)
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


BEGIN = 1_700_000_000


def restart(rules, root, charts, steps, cuts, text, end):
    """Plays the steps in several runs of the Agent. Each run ends at one of the cuts, in seconds after the begin: with `crash`
    at once, else as usual. Returns all changes of level."""
    parts, second = [[]], 0
    for step in steps:
        left = step["n"]
        while cuts and second + left > cuts[0]:
            now = cuts.pop(0) - second
            if now:
                parts[-1].append({**step, "n": now})
            left, second = left - now, second + now
            parts.append([])
        parts[-1].append({**step, "n": left})
        second += left

    found, at = [], BEGIN
    for number, part in enumerate(parts):
        last = [{"do": end}] if end == "crash" and number < len(parts) - 1 else []
        trace = rules([*charts, *part, *last], text, start={"at": at, "pause": int(number > 0)}, root=root, pause=2)
        found += list(scenario.records(trace, "alert_rule"))
        at += sum(step["n"] for step in part)
    return [{key: value for key, value in record.items() if key != "a"} for record in found]


def database(root, query):
    connection = sqlite3.connect(root / "cache/alerts.db")
    try:
        return connection.execute(query).fetchall()
    finally:
        connection.close()


@pytest.mark.parametrize("end", ("stop", "crash"))
@pytest.mark.parametrize("number", range(8))
def test_a_restart_changes_nothing(request, rules, tmp_path, number, end):
    """The same story whole, and cut by restarts: the same changes, told once, with the same numbers of the alerts."""
    rng = random.Random(f"{request.config.getoption('--seed')} {number} {end}")
    ids = ["disk.root", "disk.data", "disk.home"]
    more = ("",) if end == "crash" else ("", ", for: 30s", ", keep_firing_for: 40s", ", no_data: {critical: 1m}")
    texts = []
    for rule in range(3):
        low = rng.randint(20, 70)
        texts.append(f"{{alert: rule{rule}, expr: 'max by ({BY_NODE}, mount_point) (context_disk)', "
                     f"warning: {{above: {low}, clear: {low - 10}}}, critical: {{above: {low + 20}}}{rng.choice(more)}}}")
    texts.append("{alert: ordinary, expr: 'context_disk > 50', labels: {severity: critical}}")
    text = f"groups: [{{name: g, interval: 10s, rules: [{', '.join(texts)}]}}]"
    steps = [run(rng.randint(10, 90), {id: rng.randint(0, 100) for id in ids}) for _ in range(12)]
    length = sum(step["n"] for step in steps)
    # a chart has its first value after two seconds, and the rules run at each tenth
    cuts = sorted({second // 10 * 10 + rng.randint(0, 6) for second in rng.sample(range(20, length - 20), 4)})
    charts = [chart(id, "/" + id) for id in ids]
    whole = restart(rules, tmp_path / "whole", charts, steps, [], text, end)
    parts = restart(rules, tmp_path / "parts", charts, steps, cuts, text, end)
    if end == "crash":
        # The time of the last run and the last values were not stored, so the first run comes a few seconds early.
        def coarse(records):
            return [(r["name"], r["chart"], r["from"], r["to"], -(-r["now"] // 10)) for r in records]
        whole, parts = coarse(whole), coarse(parts)
    assert whole and parts == whole

    def log(root):
        rows = database(root, "SELECT alert, record FROM transition ORDER BY id")
        first = min(alert for alert, _ in rows)
        records = [(alert - first, json.loads(record)) for alert, record in rows]
        times = (lambda r: ()) if end == "crash" else (lambda r: (r["message"]["time_ms"], r["duration_ms"]))
        return [(alert, r["message"]["to"], r["place"]["chart"], *times(r)) for alert, r in records]

    assert log(tmp_path / "parts") == log(tmp_path / "whole")
    assert len(log(tmp_path / "whole")) == len(whole)


FULL = [chart("disk.root", "/"), run(60, {"disk.root": 95})]


def test_a_rule_without_its_file_after_a_restart(rules, tmp_path):
    rules(FULL, root=tmp_path)
    trace = rules(FULL, "groups: [", start={"at": BEGIN + 60, "pause": 1}, root=tmp_path)
    assert changes(trace) == [] and "still in use" in problems(trace)[1]
    trace = rules(FULL, "groups: []", start={"at": BEGIN + 120, "pause": 1}, root=tmp_path)
    assert changes(trace) == [("disk_usage", None, "disk.root", "critical", "clear", ", because its rule was changed")]
    assert database(tmp_path, "SELECT COUNT(*) FROM alert") == [(0,)]


def test_a_damaged_database(rules, tmp_path):
    rules(FULL, root=tmp_path)
    for junk in (b"junk" * 5000, None):
        file = tmp_path / "cache/alerts.db"
        if junk:
            file.write_bytes(junk)
        else:
            connection = sqlite3.connect(file)
            connection.execute("UPDATE alert SET state = '{}'")
            connection.commit()
            connection.close()
        trace = rules(FULL, root=tmp_path)
        assert [change[4] for change in changes(trace)] == ["critical"]
        assert problems(trace) == ["alerts.db is damaged. It is now alerts.db.bad, and a new one begins without its history"]
        assert (tmp_path / "cache/alerts.db.bad").exists()
        assert database(tmp_path, "SELECT COUNT(*) FROM transition") == [(1,)]


def test_a_disk_that_cannot_be_written(rules, tmp_path):
    (tmp_path / "cache/alerts.db").mkdir(parents=True)
    trace = rules([*FULL, run(60, {"disk.root": 10})], root=tmp_path)
    assert [change[4] for change in changes(trace)] == ["critical", "clear"]
    assert len(problems(trace)) == 1 and problems(trace)[0].startswith("alerts.db cannot be used")


def test_a_disk_that_works_again(rules, tmp_path):
    (tmp_path / "cache/alerts.db").mkdir(parents=True)
    trace = rules([*FULL, {"do": "file", "in": "cache", "name": "alerts.db"}, run(60, {"disk.root": 10})], root=tmp_path)
    assert [change[4] for change in changes(trace)] == ["critical", "clear"]
    rows = [json.loads(record) for record, in database(tmp_path, "SELECT record FROM transition ORDER BY id")]
    assert [r["message"]["to"] for r in rows] == ["Critical", "Clear"]


def test_old_transitions_are_deleted(rules, tmp_path):
    day = 86400
    steps = [chart("disk.root", "/"), chart("disk.data", "/data"), run(60, {"disk.root": 95, "disk.data": 95}),
             run(60, {"disk.root": 10, "disk.data": 95}), {"do": "suspend", "seconds": 6 * day},
             run(60, {"disk.root": 95, "disk.data": 95})]
    rules(steps, root=tmp_path)
    rows = [json.loads(record) for record, in database(tmp_path, "SELECT record FROM transition ORDER BY id")]
    # the first one of disk.data is old too, but it says since when the alert is raised
    assert [(r["place"]["chart"], r["message"]["to"]) for r in rows] == [("disk.data", "Critical"), ("disk.root", "Critical")]


def test_no_rules_no_database(rules, tmp_path):
    rules(FULL, "groups: []", root=tmp_path)
    assert not (tmp_path / "cache/alerts.db").exists()
