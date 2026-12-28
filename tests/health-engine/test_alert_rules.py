# SPDX-License-Identifier: GPL-3.0-or-later
"""The rules of alerts.d in the Agent: which data they see, which chart and node an alert has, files, and what ends an alert.

What a rule means is tested in src/crates/alert-rules.
"""

import itertools
import json
import random
import re
import shlex
import sqlite3
import subprocess
from pathlib import Path

import pytest

import scenario
from test_log import stream_conf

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

    def go(steps, text=USAGE, alerts=None, start={}, root=None, pause=0, conf=""):
        """Without `root`, the Agent knows nothing of the story before."""
        root = root or tmp_path / f"story{next(stories)}"
        return scenario.play(Path(agent).resolve(), root, [{"do": "start", **start}, *steps], alerts or {},
                             conf=f"\n[health]\n    postpone alarms during hibernation for = {pause}\n{conf}", rules={"a.yaml": text})

    return go


def changes(trace):
    """(name, node, chart, from, to, because) of each change."""
    return [(r["name"], r.get("node"), r["chart"], r["from"], r["to"], r["because"]) for r in scenario.records(trace, "alert_rule")]


ARGUMENTS = """roles host unique_id alarm_id event_id when name chart status old_status value old_value src duration raised_for units
    info value_string old_value_string expression labels warnings criticals other_warnings other_criticals class edit guid
    transition_id summary context component type""".split()


def messages(trace):
    """The arguments of each run of the notification script, by name."""
    found = []
    for record in scenario.records(trace, "alert_rule_message"):
        word, script, *arguments, output = shlex.split(record["command"])
        assert (word, script, len(arguments), output) == ("exec", "/bin/true", len(ARGUMENTS), ">/dev/null")
        found.append(dict(zip(ARGUMENTS, arguments), sent=record["now"]))
    return found


def steps_told(trace):
    return [(m["name"], m["chart"], m["old_status"], m["status"]) for m in messages(trace)]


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


def test_a_chart_that_is_collected_seldom_is_gone_later(rules):
    """A time without data says less about it."""
    before = [chart("disk.root", "/"), chart("disk.data", "/data", every=200), run(1000, {"disk.root": 10, "disk.data": 95}),
              {"do": "obsolete", "chart": "disk.data"}]
    assert [change[4] for change in changes(rules([*before, run(500, {"disk.root": 10})]))] == ["critical"]
    assert [change[4] for change in changes(rules([*before, run(700, {"disk.root": 10})]))] == ["critical", "clear"]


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


def test_the_first_file_with_rules(rules):
    """Without any rule there is no next run, until files are read again."""
    high = {"disk.root": 95}
    trace = rules([chart("disk.root", "/"), run(15, high), write("a.yaml", USAGE), {"do": "reload_alerts"}, run(12, high)], "groups: []")
    assert [change[4] for change in changes(trace)] == ["critical"]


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


def test_the_time_with_all_alerts_off_does_not_count(rules):
    held = USAGE.replace("        unit:", "        for: 5m\n        unit:")
    high = {"disk.root": 95}
    steps = [chart("disk.root", "/"), run(120, high), silence("cmd=DISABLE ALL"), run(600, high), silence("cmd=RESET")]
    assert changes(rules([*steps, run(280, high)], held)) == []
    trace = rules([*steps, run(330, high)], held)
    assert [change[4] for change in changes(trace)] == ["critical"]


def test_a_node_whose_past_is_not_read_yet(rules):
    high = {"disk.root": 95, "web:disk.root": 95}
    trace = rules([{"do": "node", "node": "web"}, chart("disk.root", "/"), chart("disk.root", "/", node="web"),
                   {"do": "unread", "node": "web"}, run(60, high), {"do": "unread", "node": "web", "on": 0}, run(20, high)])
    assert [(r.get("node"), r["now"] // 10 * 10 - BEGIN) for r in scenario.records(trace, "alert_rule")] == [(None, 10), ("web", 70)]


def test_a_child_that_connects_again(rules):
    """Its charts are gone at first, so for some time nothing is known of them."""
    connect, disconnect = {"do": "connect", "node": "web", "labels": {}}, {"do": "disconnect", "node": "web"}
    all_gone = [{"do": "obsolete", "chart": f"web:disk.{name}"} for name in ("root", "data")]
    steps = [connect, chart("disk.root", "/", node="web"), chart("disk.data", "/data", node="web"),
             run(60, {"web:disk.root": 95, "web:disk.data": 10}), disconnect, run(400, {})]
    again = [*steps, connect, *all_gone]
    trace = rules([*again, run(280, {"web:disk.data": 10})])
    assert [change[4] for change in changes(trace)] == ["critical"]
    trace = rules([*again, run(330, {"web:disk.data": 10})])
    assert changes(trace)[1:] == [("disk_usage", "web", "disk.root", "critical", "clear", ", because what it watched is gone")]


def test_a_child_whose_alerts_are_off(rules, tmp_path):
    """It has none, and one from the time before ends as soon as the child is there."""
    child = {"web:disk.root": 95, "disk.root": 95}
    steps = [{"do": "connect", "node": "web", "labels": {}}, chart("disk.root", "/"), chart("disk.root", "/", node="web"), run(100, child)]
    stream_conf(tmp_path, "    health enabled = no\n")
    assert [change[1] for change in changes(rules(steps, root=tmp_path))] == [None]
    stream_conf(tmp_path, "")
    assert [change[1] for change in changes(rules(steps, root=tmp_path, start={"at": BEGIN + 200}))] == ["web"]
    stream_conf(tmp_path, "    health enabled = no\n")
    trace = rules(steps, root=tmp_path, start={"at": BEGIN + 400})
    assert changes(trace) == [("disk_usage", "web", "disk.root", "critical", "clear", ", because what it watched is gone")]


def test_a_node_without_any_data_is_not_there(rules):
    """So nothing can be said of what an alert watches on it."""
    text = USAGE.replace(BY_NODE, "netdata_host_name").replace(
        'context_disk{netdata_dimension_name="used"}', 'label_replace(context_disk, "netdata_host_name", "web", "", "")')
    charts = [chart("disk.root", "/"), chart("disk.data", "/data"), chart("disk.root", "/web", node="web")]
    for value, expected in (None, ["critical"]), (10, ["critical", "clear"]):
        web = {"web:disk.root": value} if value else {}
        trace = rules([{"do": "node", "node": "web"}, *charts, run(60, {"disk.root": 95, "disk.data": 10, **web}),
                       run(3800, {"disk.data": 10, **web})], text)
        assert [change[4] for change in changes(trace)] == expected and changes(trace)[0][1] == "web"


def test_what_a_reload_of_alerts_d_tells(rules):
    steps = [{"do": "reload_alerts"}, write("a.yaml", "groups: ["), write("b.yaml", "groups: 1"), {"do": "reload_alerts"},
             write("a.yaml", USAGE), write("b.yaml"), {"do": "reload_alerts"}]
    trace = rules([chart("disk.root", "/"), *steps, run(20, {"disk.root": 95})])
    first, broken, last = [r["problems"] for r in scenario.records(trace, "reload_alerts")]
    assert (first, last) == ("", "") and len(problems(trace)) >= 2
    assert [line[line.index("alerts.d/"):] for line in broken.splitlines()] == problems(trace)
    assert [change[4] for change in changes(trace)] == ["critical"]


def test_no_alerts_in_netdata_conf(rules, tmp_path):
    trace = rules([chart("disk.root", "/"), {"do": "reload_alerts"}, run(30, {"disk.root": 95})], root=tmp_path, conf="    enabled = no\n")
    record, = scenario.records(trace, "reload_alerts")
    assert record["problems"] == "The alerts are disabled in netdata.conf."
    assert changes(trace) == [] and not (tmp_path / "cache/alerts.db").exists()


ORDINARY = """groups: [{name: g, interval: 10s, rules: [{alert: ordinary, expr: 'context_disk > 50'}, {alert: gone, expr: 'absent(context_disk)'}]}]"""


def write(name, text=None):
    return {"do": "file", "in": "alerts.d", "name": name, **({"text": text} if text else {})}


@pytest.mark.parametrize("files", [[write("a.yaml", ORDINARY.replace("name: g", "name: h"))], [write("a.yaml"), write("b.yaml", ORDINARY)]],
                         ids=["group", "file"])
def test_a_new_name_of_a_group_or_file(rules, tmp_path, files):
    high, low = {"disk.root": 95}, {"disk.root": 10}
    trace = rules([chart("disk.root", "/"), run(60, high), *files, {"do": "reload"}, run(60, high), run(60, low)], ORDINARY,
                  root=tmp_path, pause=10, start={"pause": 1})
    assert steps_told(trace) == [("ordinary", "disk.root:used", "CLEAR", "WARNING"), ("ordinary", "disk.root:used", "WARNING", "CLEAR")]
    assert len({m["alarm_id"] for m in messages(trace)}) == 1
    assert int(messages(trace)[1]["raised_for"]) in range(110, 121)
    assert database(tmp_path, "SELECT * FROM mail") == []


def test_a_name_that_cannot_be_shown(rules):
    """The Agent keeps names as C strings, so nothing would be left of this one."""
    trace = rules([chart("disk.root", "/"), run(20, {"disk.root": 95}), {"do": "get", "path": "/api/v3/alerts", "query": "options=summary"}],
                  USAGE.replace("alert: disk_usage", 'alert: "\\0abc"'))
    problem, *_ = problems(trace)
    assert "control character" in problem and changes(trace) == []


@pytest.mark.parametrize("seconds", [3, 8, 9, 15, 7200])
def test_a_clock_that_jumps_clears_nothing(rules, seconds):
    """HEALTH and the rules do not see a sleep at the same lengths, and HEALTH then holds back its nodes."""
    high = {"disk.root": 95}
    trace = rules([chart("disk.root", "/"), run(117, high), {"do": "suspend", "seconds": seconds}, run(200, high)], ORDINARY,
                  pause=60, start={"pause": 1})
    assert [change[0] for change in changes(trace)] == ["ordinary"]


def test_the_pause_after_the_start(rules):
    def raised(*steps):
        trace = rules([run(20, {}), *steps, chart("disk.root", "/"), run(100, {"disk.root": 95})], pause=60, start={"pause": 1})
        change, = scenario.records(trace, "alert_rule")
        return change["now"]

    start = raised(run(10, {}))
    # a clock that goes back does not make it longer
    assert start - raised(run(10, {}), {"do": "suspend", "seconds": -7200}) == 7200
    # and silences do not make it shorter
    off, on = ({"do": "silence", "query": f"cmd={command}"} for command in ("DISABLE ALL", "RESET"))
    assert raised(off, run(10, {}), on) == start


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
    at once, else as usual. Returns all changes of level, and for each run its end and its messages."""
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

    found, told, at = [], [], BEGIN
    for number, part in enumerate(parts):
        last = [{"do": end}] if end == "crash" and number < len(parts) - 1 else []
        trace = rules([*charts, *part, *last], text, start={"at": at, "pause": int(number > 0)}, root=root, pause=2)
        found += list(scenario.records(trace, "alert_rule"))
        at += sum(step["n"] for step in part)
        told.append((at, messages(trace)))
    return [{key: value for key, value in record.items() if key != "a"} for record in found], told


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
    whole, whole_told = restart(rules, tmp_path / "whole", charts, steps, [], text, end)
    parts, parts_told = restart(rules, tmp_path / "parts", charts, steps, cuts, text, end)

    def by_alert(told):
        """The messages about each alert. Only one that was on its way at a crash comes again, once after each crash.
        A run that crashes right after its start sends nothing, so it comes in the next one."""
        found, before, crashed = {}, {}, 0
        for number, (ended, part) in enumerate(told):
            for m in part:
                id = m["transition_id"]
                last, before[id] = before.get(id), (number, m["sent"])
                if last:
                    quiet = not any(messages for _, messages in told[last[0] + 1:number])
                    assert end == "crash" and last[0] < number and quiet and last[1] >= told[last[0]][0] - 2 and m["sent"] <= crashed + 5
                    continue
                found.setdefault((m["name"], m["chart"]), []).append((m["old_status"], m["status"]))
            crashed = ended
        return found
    assert whole_told[0][1] and by_alert(parts_told) == by_alert(whole_told)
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
    beginnings, = database(tmp_path / "whole", """SELECT count(*) FROM transition
        WHERE json_extract(record, '$.message.from') = json_extract(record, '$.message.to')""")
    assert len(log(tmp_path / "whole")) == len(whole) + beginnings[0]


FULL = [chart("disk.root", "/"), run(60, {"disk.root": 95})]


def test_what_the_log_knows_of_an_alert(rules, tmp_path):
    """Each alert has a last transition from its first run on, and each transition the text of its rule at that time."""
    own = "overrides: [{alert: disk_usage, labels: {mount_point: /data}, critical: {above: 99}}]\n"
    steps = [chart("disk.root", "/"), chart("disk.data", "/data"), run(30, {"disk.root": 10, "disk.data": 10}), write("a.yaml", USAGE + own),
             {"do": "reload"}, run(30, {"disk.root": 85, "disk.data": 85})]
    trace = rules(steps, root=tmp_path)
    assert [change[2:5] for change in changes(trace)] == [("disk.root", "clear", "warning"), ("disk.data", "clear", "warning")]
    assert [m["event_id"] for m in messages(trace)] == ["2", "2"]
    found = database(tmp_path, """SELECT t.record, d.record FROM transition t JOIN definition d ON d.uuid = t.definition ORDER BY t.id""")
    found = [(json.loads(record), json.loads(definition)["levels"]) for record, definition in found]
    usual = ["above: 80, clear: 70", "above: 90, clear: 80"]
    assert [(t["place"]["chart"], t["message"]["from"], t["message"]["to"], t["duration_ms"], levels) for t, levels in found] == [
        ("disk.root", "Clear", "Clear", 0, usual), ("disk.data", "Clear", "Clear", 0, usual),
        ("disk.root", "Clear", "Warning", 30_000, usual), ("disk.data", "Clear", "Warning", 30_000, ["above: 80, clear: 70", "above: 99, clear: 80"])]
    last = database(tmp_path, "SELECT count(*) FROM alert a JOIN transition t ON t.id = a.transition_id AND t.definition = a.definition")
    assert last == [(2,)]


def test_a_rule_without_its_file_after_a_restart(rules, tmp_path):
    rules(FULL, root=tmp_path)
    trace = rules(FULL, "groups: [", start={"at": BEGIN + 60, "pause": 1}, root=tmp_path)
    assert changes(trace) == [] and "still in use" in problems(trace)[1]
    trace = rules(FULL, "groups: []", start={"at": BEGIN + 120, "pause": 1}, root=tmp_path)
    assert changes(trace) == [("disk_usage", None, "disk.root", "critical", "clear", ", because its rule was changed")]
    assert database(tmp_path, "SELECT COUNT(*) FROM alert") == [(0,)]


def test_a_rule_that_was_removed_stays_away(rules, tmp_path):
    """Also after a crash, and when the files are broken then."""
    root, high = chart("disk.root", "/"), {"disk.root": 95}
    rules([root, run(60, {"disk.root": 10})], root=tmp_path)
    rules([root, run(5, {"disk.root": 10}), {"do": "crash"}], "groups: []", start={"at": BEGIN + 100}, root=tmp_path)
    assert database(tmp_path, "SELECT name, text FROM file") == [("a.yaml", "groups: []")]
    trace = rules([root, run(120, high)], "groups: [", start={"at": BEGIN + 200}, root=tmp_path)
    assert "still in use" in problems(trace)[1] and changes(trace) == []


def test_a_rule_that_was_removed_while_the_disk_does_not_work(rules, tmp_path):
    root, blocked = chart("disk.root", "/"), tmp_path / "cache/alerts.db-shm"
    rules([root, run(60, {"disk.root": 10})], root=tmp_path)
    blocked.mkdir()
    works = {"do": "file", "in": "cache", "name": blocked.name}
    trace = rules([root, run(60, {"disk.root": 10}), works, run(20, {"disk.root": 10}), {"do": "crash"}], "groups: []",
                  start={"at": BEGIN + 100}, root=tmp_path)
    assert len(problems(trace)) == 2 and problems(trace)[1] == "alerts.db works again, and has all changes"
    assert database(tmp_path, "SELECT name, text FROM file") == [("a.yaml", "groups: []")]


@pytest.mark.parametrize("value, told", [(95, [("CLEAR", "CRITICAL")]), (10, [])])
def test_a_crash_while_the_disk_does_not_work(rules, tmp_path, value, told):
    """The guide says so: a message can come again, or that of the end is missing. Without it nobody would hear of the alert at all."""
    root, blocked = chart("disk.root", "/"), tmp_path / "cache/alerts.db-shm"
    rules([root, run(80, {"disk.root": 10})], root=tmp_path)
    blocked.mkdir()
    trace = rules([root, run(80, {"disk.root": 95}), {"do": "crash"}], start={"at": BEGIN + 1000}, root=tmp_path)
    assert [(m["old_status"], m["status"]) for m in messages(trace)] == [("CLEAR", "CRITICAL")]
    blocked.rmdir()
    trace = rules([root, run(80, {"disk.root": value})], start={"at": BEGIN + 2000}, root=tmp_path)
    assert [(m["old_status"], m["status"]) for m in messages(trace)] == told


def test_the_value_of_a_raised_alert_is_stored(rules, tmp_path):
    rules([chart("disk.root", "/"), chart("disk.data", "/data"), run(80, {"disk.root": 91, "disk.data": 5}),
           run(130, {"disk.root": 97, "disk.data": 6}), {"do": "crash"}], root=tmp_path)
    stored = [json.loads(state)["alert"] for state, in database(tmp_path, "SELECT state FROM alert ORDER BY id")]
    assert sorted((one["level"], one["value"]) for one in stored) == [("Clear", "5"), ("Critical", "97")]
    raised, = [one for one in stored if one["level"] == "Critical"]
    assert raised["value_ms"] >= (BEGIN + 210 - 70) * 1000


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


@pytest.mark.parametrize("why", ["file is not a database", "database disk image is malformed"])
def test_what_is_kept_of_a_damaged_database(rules, tmp_path, why):
    """All of its files, in place of those of an earlier time: its log has nothing to do with the new database."""
    rules(FULL, root=tmp_path)
    file, bad, log = (tmp_path / f"cache/alerts.db{end}" for end in ("", ".bad", ".bad-wal"))
    whole = file.read_bytes()
    first_page = b"" if "not" in why else whole[:4096]
    content = first_page + b"junk" * ((len(whole) - len(first_page)) // 4)
    file.write_bytes(content)
    bad.write_text("old")
    log.write_text("old")
    reader = sqlite3.connect(file)
    if first_page:
        # so that SQLite leaves the log when the Agent closes the database
        reader.execute("BEGIN")
        reader.execute("PRAGMA user_version").fetchall()
    trace = rules(FULL, root=tmp_path)
    reader.close()
    assert len(problems(trace)) == 1 and problems(trace)[0].startswith("alerts.db is damaged.")
    assert bad.read_bytes() == content and log.exists() == bool(first_page) and (not log.exists() or log.read_bytes() != b"old")
    assert f"ALERT RULES: alerts.db: {why}: " in (tmp_path / "agent.log").read_text()
    assert database(tmp_path, "SELECT COUNT(*) FROM transition") == [(1,)]


def test_a_damaged_database_that_cannot_be_renamed(rules, tmp_path):
    (tmp_path / "cache/alerts.db.bad/full").mkdir(parents=True)
    (tmp_path / "cache/alerts.db").write_bytes(b"junk" * 5000)
    trace = rules(FULL, root=tmp_path)
    assert [change[4] for change in changes(trace)] == ["critical"]
    assert "ALERT RULES: cannot rename " in (tmp_path / "agent.log").read_text()


def test_a_database_that_cannot_be_looked_for(rules, tmp_path):
    """It is not as if there were none: what it has is missing."""
    file = tmp_path / "cache/alerts.db"
    file.parent.mkdir()
    file.symlink_to(file)
    problem, = problems(rules([run(20, {})], "groups: []", root=tmp_path))
    assert problem.startswith("alerts.db cannot be used")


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


def test_a_statement_that_fails_while_it_runs(rules, tmp_path):
    """As on a full disk. The alert is in the database before its transition, so this goes on until the alert is clear."""
    root, high, low = chart("disk.root", "/"), run(60, {"disk.root": 95}), run(60, {"disk.root": 10})
    rules([root, low], root=tmp_path)
    connection = sqlite3.connect(tmp_path / "cache/alerts.db")
    connection.execute("CREATE TRIGGER full BEFORE INSERT ON transition WHEN EXISTS "
                       "(SELECT 1 FROM alert WHERE json_extract(state, '$.alert.level') = 'Critical') BEGIN SELECT RAISE(ABORT, 'full'); END")
    connection.commit()
    connection.close()
    trace = rules([root, high, low], root=tmp_path, start={"at": BEGIN + 100})
    assert [change[4] for change in changes(trace)] == ["critical", "clear"]
    assert len(problems(trace)) == 2 and problems(trace)[1] == "alerts.db works again, and has all changes"
    rows = [json.loads(record) for record, in database(tmp_path, "SELECT record FROM transition ORDER BY id")]
    assert [r["message"]["to"] for r in rows] == ["Clear", "Critical", "Clear"]


def test_a_disk_that_works_again_has_an_old_database(rules, tmp_path):
    high, low = run(60, {"disk.root": 95}), run(60, {"disk.root": 10})
    rules([chart("disk.root", "/"), high], root=tmp_path)
    blocked = tmp_path / "cache/alerts.db-shm"  # SQLite cannot even read then
    blocked.mkdir()
    works = {"do": "file", "in": "cache", "name": blocked.name}
    trace = rules([chart("disk.root", "/"), high, low, works, low], root=tmp_path, start={"at": 1_700_001_000})
    assert [change[4] for change in changes(trace)] == ["critical", "clear"]
    levels = [json.loads(state)["alert"]["level"] for state, in database(tmp_path, "SELECT state FROM alert")]
    assert levels == ["Clear"] and database(tmp_path, "SELECT * FROM mail") == []
    trace = rules([chart("disk.root", "/"), low], root=tmp_path, start={"at": 1_700_002_000})
    assert changes(trace) == [] and messages(trace) == []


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


def test_what_a_message_says(rules):
    text = f"""
groups:
- name: disks
  interval: 10s
  rules:
  - alert: disk_usage
    expr: max by ({BY_NODE}, mount_point) (context_disk)
    warning: {{above: 80, clear: 70}}
    critical: {{above: 95}}
    unit: "%"
    notify: ops
    labels: {{class: Utilization, component: Disk, type: System}}
    annotations: {{summary: "Disk {{{{ $labels.mount_point }}}} is {{{{ $value }}}}% full", description: "it's $5 `now`"}}
  - {{alert: whole, expr: sum(context_disk), warning: {{above: 150}}}}
"""
    steps = [chart("disk.root", "/"), chart("disk.data", "/data"), run(30, {"disk.root": 85, "disk.data": 90}),
             run(30, {"disk.root": 97, "disk.data": 10}), run(30, {"disk.root": 10, "disk.data": 10})]
    told = messages(rules(steps, text))
    assert sorted((m["when"], m["name"], m["chart"], m["old_status"], m["status"], m["roles"]) for m in told) == [
        ("1700000010", "disk_usage", "disk.data", "CLEAR", "WARNING", "ops"),
        ("1700000010", "disk_usage", "disk.root", "CLEAR", "WARNING", "ops"),
        ("1700000010", "whole", "context.disk", "CLEAR", "WARNING", "root"),
        ("1700000040", "disk_usage", "disk.data", "WARNING", "CLEAR", "ops"),
        ("1700000040", "disk_usage", "disk.root", "WARNING", "CRITICAL", "ops"),
        ("1700000040", "whole", "context.disk", "WARNING", "CLEAR", "root"),
        ("1700000070", "disk_usage", "disk.root", "CRITICAL", "CLEAR", "ops")]
    last = told[-1]
    root = [m for m in told if m["chart"] == "disk.root"]
    assert {m["alarm_id"] for m in root} == {m["unique_id"] for m in root} == {last["alarm_id"]}
    # never one of health.d, and with room for more
    assert 1 << 31 <= int(last["alarm_id"]) < 3 << 30
    assert [m["event_id"] for m in root] == ["1", "2", "3"]
    assert [(m["duration"], m["raised_for"]) for m in root] == [("0", "0"), ("30", "30"), ("30", "60")]
    assert (last["value"], last["old_value"], last["value_string"], last["old_value_string"]) == ("10", "97", "10%", "97%")
    assert (root[0]["old_value"], root[0]["warnings"], root[0]["criticals"]) == ("nan", "2", "0")
    assert root[0]["other_warnings"] == "disk_usage=1700000010,whole=1700000010"
    assert (last["class"], last["component"], last["type"], last["context"]) == ("Utilization", "Disk", "System", "context.disk")
    assert last["summary"] == "Disk / is 10% full" and last["info"] == "it's _5 'now'"
    assert last["src"].startswith("line=6,file=/") and last["src"].endswith("/alerts.d/a.yaml")
    assert "/edit-config alerts.d/a.yaml=6=" in last["edit"] and "mount_point = /" in last["labels"]


def test_all_who_were_told_hear_of_the_end(rules):
    without = USAGE.replace("        notify: sysadmin\n", "")
    steps = [chart("disk.root", "/"), run(30, {"disk.root": 85}), write("a.yaml", without), {"do": "reload"},
             run(30, {"disk.root": 95}), run(30, {"disk.root": 10})]
    assert [m["roles"] for m in messages(rules(steps))] == ["sysadmin", "root", "sysadmin root"]


def test_messages_that_say_why(rules):
    before = [chart("disk.root", "/"), chart("disk.data", "/data"), run(60, {"disk.root": 10, "disk.data": 95})]
    trace = rules([*before, {"do": "obsolete", "chart": "disk.data"}, run(330, {"disk.root": 10})])
    assert [m["info"] for m in messages(trace)] == ["", "The alert ended, because what it watched is gone. "]
    trace = rules([*before, run(400, {"disk.root": 10})], USAGE.replace("        unit:", "        no_data: {critical: 2m}\n        unit:")
                  .replace("above: 90", "above: 99"))
    assert [(m["old_status"], m["status"], m["value"], m["value_string"]) for m in messages(trace)] == [
        ("CLEAR", "WARNING", "95", "95%"), ("WARNING", "CRITICAL", "nan", "no data")]


def test_a_long_text_stops_no_message(rules):
    text = USAGE + "          description: \"" + "\u00e4'" * 5000 + "\"\n"
    told, = messages(rules([chart("disk.root", "/"), run(30, {"disk.root": 95})], text))
    assert 2500 < len(told["info"]) < 5000 and told["info"] == ("\u00e4'" * 5000)[:len(told["info"])]


def silence(query):
    return {"do": "silence", "query": query}


def test_silences(rules):
    charts = [chart("disk.root", "/"), chart("disk.data", "/data")]
    high, low = {"disk.root": 95, "disk.data": 95}, {"disk.root": 10, "disk.data": 10}
    only_high, only_low = {"disk.root": 95}, {"disk.root": 10}
    # only the selected chart is silent, and is told when the silence ends
    trace = rules([silence("cmd=SILENCE&chart=disk.root"), *charts, run(60, high), silence("cmd=RESET"), run(20, high)])
    assert [(m["chart"], m["sent"] // 10 * 10 - BEGIN) for m in messages(trace)] == [("disk.data", 10), ("disk.root", 60)]
    # nobody hears of what came and went meanwhile
    trace = rules([silence("cmd=SILENCE ALL"), *charts, run(60, high), run(60, low), silence("cmd=RESET"), run(20, low)])
    assert messages(trace) == [] and len(changes(trace)) == 4
    # an end waits for the end of the silence, also of alerts that are disabled one by one
    for command in "SILENCE", "DISABLE":
        trace = rules([charts[0], run(60, only_high), silence(f"cmd={command}&alarm=disk_usage"), run(60, only_low), silence("cmd=RESET"), run(20, only_low)])
        assert [(m["status"], m["sent"] // 10 * 10 - BEGIN) for m in messages(trace)] == [("CRITICAL", 10), ("CLEAR", 120)], command
    # without any run nothing changes
    trace = rules([charts[0], run(60, only_high), silence("cmd=DISABLE ALL"), run(60, only_low), silence("cmd=RESET"), run(20, only_low)])
    assert [(change[4], now) for change, now in zip(changes(trace), (r["now"] // 10 * 10 - BEGIN for r in scenario.records(trace, "alert_rule")))] == [
        ("critical", 10), ("clear", 120)]


def test_a_silence_by_node_or_context(rules):
    high = {"disk.root": 95, "web:disk.root": 95}
    steps = [{"do": "node", "node": "web"}, chart("disk.root", "/"), chart("disk.root", "/", node="web"), run(30, high)]
    for query, of_web in ("hosts=web", [False]), ("hosts=unittest", [True]), ("context=context.disk", []), ("context=disk.root", [False, True]):
        told = messages(rules([silence(f"cmd=SILENCE&{query}"), *steps]))
        assert sorted(m["host"] == "web" for m in told) == of_web, query


NOTIFY = Path(__file__).resolve().parents[2] / "src/health/notifications/alarm-notify.sh.in"

RECEIVERS = """
SEND_EMAIL="YES"
EMAIL_SENDER="netdata@example.com"
DEFAULT_RECIPIENT_EMAIL="someone@example.com"
SEND_SLACK="YES"
SLACK_WEBHOOK_URL="http://slack.invalid/"
DEFAULT_RECIPIENT_SLACK="alarms"
SEND_DISCORD="YES"
DISCORD_WEBHOOK_URL="http://discord.invalid/"
DEFAULT_RECIPIENT_DISCORD="alarms"
SEND_PD="YES"
USE_PD_VERSION="2"
DEFAULT_RECIPIENT_PD="key"
SEND_OPSGENIE="YES"
OPSGENIE_API_KEY="key"
"""

FAKE = """#!/usr/bin/env python3
import json, os, sys
with open(os.environ["FAKE_LOG"], "a") as log:
    text = sys.stdin.read() if "sendmail" in sys.argv[0] else ""
    log.write(json.dumps([os.path.basename(sys.argv[0]), sys.argv[1:], text]) + "\\n")
print("200", end="")
"""


def test_the_real_script(rules, tmp_path):
    """alarm-notify.sh gets what the Agent would give it, and what would leave the machine is noted instead."""
    texts = [chart("disk.root", "/"), run(30, {"disk.root": 85}), run(30, {"disk.root": 95}), run(30, {"disk.root": 10})]
    text = USAGE + "          description: \"a \\\"quoted\\\" text, <b>, \\\\, 50% \u00e4 $x\"\n      - {alert: whole, expr: sum(context_disk), warning: {above: 80}}\n"
    trace = rules(texts, text)
    script = tmp_path / "alarm-notify.sh"
    script.write_text(re.sub(r"@\w+_POST@", str(tmp_path), NOTIFY.read_text()))
    (tmp_path / "health_alarm_notify.conf").write_text(RECEIVERS)
    (tmp_path / "bin").mkdir()
    for name in ("curl", "sendmail"):
        (tmp_path / "bin" / name).write_text(FAKE)
        (tmp_path / "bin" / name).chmod(0o755)
    log = tmp_path / "sent.jsonl"
    environment = {"PATH": f"{tmp_path}/bin:/usr/bin:/bin", "FAKE_LOG": str(log), "TZ": "UTC", "NETDATA_USER_CONFIG_DIR": str(tmp_path),
                   "NETDATA_STOCK_CONFIG_DIR": str(tmp_path), "NETDATA_CACHE_DIR": str(tmp_path), "LC_ALL": "C.UTF-8"}
    seen = {}
    for record in scenario.records(trace, "alert_rule_message"):
        arguments = shlex.split(record["command"])[2:-1]
        log.unlink(missing_ok=True)
        done = subprocess.run(["bash", script, *arguments], env=environment, capture_output=True, text=True, timeout=60)
        assert done.returncode == 0, done.stderr[-2000:]
        told = dict(zip(ARGUMENTS, arguments))
        for program, sent, mail in map(json.loads, log.read_text().splitlines()):
            if program == "sendmail":
                assert "example.com" in mail and told["name"] in mail
                seen.setdefault((told["name"], "email"), []).append(told["status"])
                continue
            bodies = [sent[i + 1] for i, word in enumerate(sent) if word in ("-d", "--data", "--data-binary", "--data-urlencode")]
            address, = [word for word in sent if word.startswith("http")]
            for body in bodies:
                body = body.removeprefix("payload=")
                content = json.loads(body)
                key = content.get("dedup_key") or content.get("alias") or ""
                seen.setdefault((told["name"], address.split("/")[2]), []).append((told["status"], key))
    whole = [name for alert, name in seen if alert == "whole"]
    usage = [name for alert, name in seen if alert == "disk_usage"]
    assert sorted(whole) == sorted(usage) and len(usage) == 5
    for (alert, name), sent in seen.items():
        states = [one if name == "email" else one[0] for one in sent]
        assert states == (["WARNING", "CRITICAL", "CLEAR"] if alert == "disk_usage" else ["WARNING", "CLEAR"]), (alert, name)
        if name != "email":
            assert len({key for _, key in sent}) == 1, (alert, name)  # one incident, that the end closes
