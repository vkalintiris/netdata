# SPDX-License-Identifier: GPL-3.0-or-later
"""What Netdata Cloud hears of the alerts of alerts.d, beside those of health.d. `cloud.py` takes the place of Cloud."""

import contextlib
import random
import sqlite3
import uuid

import pytest

import scenario
from cloud import Cloud, RAISED
from test_alert_rules import BEGIN, USAGE, chart, random_run, rules, run  # noqa: F401  rules is a fixture
from test_alert_rules_api import OLD, WHOLE, answers, get
from test_alert_rules_config import ALL, ask
from test_log import connect, disconnect, stream_conf

# longer than the time after which Cloud hears that an alert which is well was removed
LONG = 700
NO_RULES = "groups: []"


def cloud(what, **more):
    return {"do": "cloud", "what": what, **more}


KNOWN = [cloud("know"), cloud("online"), cloud("stream")]


def known(seen):
    """An Agent comes back to a Cloud that remembers it, and says the sums it has."""
    ids = {name: id for id, name in seen.nodes.items()}
    return [cloud("know"), cloud("online"), cloud("stream", versions=[seen.version(ids[name]) for name in ("unittest", "web") if name in ids])]


def file(text):
    return {"do": "file", "in": "alerts.d", "name": "a.yaml", "text": text}


def told_ends(told):
    """Each start has one end, and nobody hears the same twice."""
    levels = {}
    for _, key, before, status, _ in told:
        assert levels.get(key, "CLEAR") == before != status, [(at - BEGIN, *more) for at, one, *more, _ in told if one == key]
        levels[key] = status


def listed(answer):
    """The raised alerts that the Agent shows."""
    names = {node["ni"]: node["nm"] for node in answer["nodes"]}
    return sorted((names[one["ni"]], one["nm"], one["ch"], one["st"]) for one in answer["alert_instances"])


def raised(cloud):
    return [state for state in cloud.states() if state[-1] in RAISED]


def test_the_life_of_an_alert(rules):
    trace = rules([chart("disk.root", "/"), chart("disk.data", "/data"), *KNOWN, run(30, {"disk.root": 10, "disk.data": 10}),
                   cloud("version"), run(30, {"disk.root": 85}), run(30, {"disk.root": 95}), cloud("version"), run(60, {"disk.root": 10}),
                   cloud("version"), cloud("configs")])
    seen = Cloud().play(trace)
    assert seen.steps_told() == [("disk_usage", "disk.root", "CLEAR", "WARNING"), ("disk_usage", "disk.root", "WARNING", "CRITICAL"),
                                 ("disk_usage", "disk.root", "CRITICAL", "CLEAR")]
    assert seen.states() == [("unittest", "disk_usage", "disk.data", "CLEAR"), ("unittest", "disk_usage", "disk.root", "CLEAR")]
    warning, critical = [entry for entry in seen.entries if entry["status"] in RAISED]
    assert (warning["when"], warning["old_status"], warning["duration"]) == (BEGIN + 40, "CLEAR", 30)
    assert (critical["when"], critical["old_status"], critical["duration"], critical["non_clear_duration"]) == (BEGIN + 70, "WARNING", 30, 30)
    assert (critical["value"], critical["old_value"], critical["value_string"], critical["old_value_string"]) == (95, 85, "95%", "85%")
    assert (critical["summary"], critical["chart_name"], critical["chart_context"]) == ("Disk / is 95% full", "disk.root", "context.disk")
    assert critical["conf_source"].startswith("line=6,file=/") and "/edit-config alerts.d/a.yaml=6=" in critical["command"]
    assert critical["silenced"] == 0 and critical["last_repeat"] == 0
    config = seen.configs[critical["config_hash"]]
    assert (config["template"], config["alarm"], config["on_chart"]) == ("disk_usage", "", "context.disk")
    assert (config["warning_expr"], config["critical_expr"]) == ("above: 80, clear: 70", "above: 90, clear: 80")
    assert config["calculation_expr"].startswith("max by (") and config["recipient"] == "sysadmin" and config["units"] == "%"
    assert (config["classification"], config["type"], config["component"]) == ("Other",) * 3 and config["p_update_every"] == 10


def test_an_end_without_the_alert(rules):
    """People hear that a rule or a chart is gone. Cloud then forgets the alert, a second later at the earliest."""
    trace = rules([chart("disk.root", "/"), chart("disk.data", "/data"), *KNOWN, run(60, {"disk.root": 95, "disk.data": 85}),
                   {"do": "obsolete", "chart": "disk.data"}, run(330, {"disk.root": 95}), cloud("version"), file(NO_RULES), {"do": "reload"},
                   run(30, {}), cloud("version"), run(LONG, {}), cloud("version")])
    seen = Cloud().play(trace)
    ends = [(chart, info) for _, (_, _, chart), _, status, info in seen.told if status == "CLEAR"]
    assert ends == [("disk.data", "The alert ended, because what it watched is gone. "),
                    ("disk.root", "The alert ended, because its rule was changed. ")]
    assert seen.states() == [] and [entry["status"] for entry in seen.entries[-2:]] == ["REMOVED", "REMOVED"]
    told_ends(seen.told)


def test_an_end_does_not_wait_for_the_next_run(rules):
    """That would come only minutes later."""
    text = USAGE.replace("every: 10s", "every: 10m").replace("interval: 10s", "interval: 10m")
    trace = rules([chart("disk.root", "/"), *KNOWN, run(1210, {"disk.root": 95}), file(NO_RULES), {"do": "reload_alerts"}, run(30, {"disk.root": 95})], text)
    told = Cloud().play(trace).told
    assert text != USAGE and [(status, at >= BEGIN + 1210) for at, *_, status, _ in told] == [("CRITICAL", False), ("CLEAR", True)]


def test_an_end_that_nobody_wants_to_hear(rules):
    text = USAGE.replace("notify: sysadmin", "notify_clear: false")
    trace = rules([chart("disk.root", "/"), *KNOWN, run(60, {"disk.root": 95}), run(40, {"disk.root": 10}), cloud("version"),
                   run(60, {"disk.root": 95}), cloud("version"), cloud("configs")], text)
    seen = Cloud().play(trace)
    assert seen.steps_told() == [("disk_usage", "disk.root", "CLEAR", "CRITICAL")] * 2
    config, = seen.configs.values()
    assert (config["options"], config["recipient"]) == ("no-clear-notification", "root")


def test_missing_data(rules):
    """A raised alert says since when, and nobody is told: the entry comes again with its old time."""
    trace = rules([chart("disk.root", "/"), *KNOWN, run(30, {"disk.root": 95}), run(LONG, {}), cloud("version"),
                   run(60, {"disk.root": 95}), cloud("version")])
    seen = Cloud().play(trace)
    first, missing, back = [entry for entry in seen.entries if entry["status"] == "CRITICAL"]
    assert first["when"] == missing["when"] == back["when"] and first["transition_id"] == missing["transition_id"] == back["transition_id"]
    assert first["rendered_info"] == back["rendered_info"] == "" and missing["rendered_info"].startswith("No data since 2023-11-14 22:14 UTC, last value 95%")
    assert len(seen.told) == 1


def test_data_that_is_missing_too_long(rules):
    trace = rules([chart("disk.root", "/"), *KNOWN, run(30, {"disk.root": 10}), run(LONG, {}), cloud("version")],
                  USAGE.replace('unit: "%"', 'unit: "%"\n        no_data: {warning: 1m}'))
    seen = Cloud().play(trace)
    (*_, info), = seen.told
    assert info.startswith("No data since") and seen.entries[-1]["value_string"] == "-"


def test_a_rule_that_changed(rules):
    """The raised alert has another configuration then, and nobody is told."""
    trace = rules([chart("disk.root", "/"), *KNOWN, run(30, {"disk.root": 95}), file(USAGE.replace("clear: 70", "clear: 60")), {"do": "reload"},
                   run(60, {"disk.root": 95}), cloud("version"), cloud("configs")])
    seen = Cloud().play(trace)
    first, second = [entry for entry in seen.entries if entry["status"] == "CRITICAL"]
    assert first["config_hash"] != second["config_hash"] and first["when"] == second["when"] and len(seen.told) == 1
    assert seen.configs[second["config_hash"]]["warning_expr"] == "above: 80, clear: 60"


def test_an_infinite_value(rules):
    text = f"groups: [{{name: g, interval: 10s, rules: [{{alert: ratio, expr: 'context_disk / 0', warning: {{above: 5}}}}]}}]"
    seen = Cloud().play(rules([chart("disk.root", "/"), *KNOWN, run(60, {"disk.root": 95}), cloud("version")], text))
    entry, = seen.entries
    assert entry["value"] > 1e300 and entry["value_string"] == "infinite"


def test_an_agent_that_cloud_does_not_know(rules):
    """It writes nothing for Cloud. When it is claimed, Cloud hears of what is raised."""
    steps = [chart("disk.root", "/"), run(60, {"disk.root": 95})]
    trace = rules([*steps, *KNOWN, run(30, {"disk.root": 95}), cloud("version")])
    seen = Cloud().play(trace)
    entry, = seen.entries
    assert (entry["status"], entry["when"]) == ("CRITICAL", BEGIN + 10)


@pytest.mark.parametrize("end", ("stop", "crash"))
def test_what_happened_while_the_agent_was_away(rules, tmp_path, end):
    """After a restart Cloud hears only of what is another now. In a crash, the tables for Cloud are those of an earlier time."""
    charts = [chart("disk.root", "/"), chart("disk.data", "/data"), chart("disk.home", "/home")]
    seen = Cloud()
    seen.play(rules([*charts, *KNOWN, run(60, {"disk.root": 95, "disk.data": 95, "disk.home": 10}), cloud("version")], root=tmp_path, start={"save": 1}))
    told, at = len(seen.told), BEGIN + 60
    if end == "crash":
        seen.play(rules([*charts, *known(seen), run(60, {"disk.root": 95, "disk.data": 10, "disk.home": 95}), {"do": "crash"}], root=tmp_path,
                        start={"at": at, "restart": 1}))
        at += 60
    assert len(seen.told) >= told
    trace = rules([*charts, *known(seen), run(LONG, {"disk.root": 95, "disk.data": 10, "disk.home": 95}), cloud("version"),
                   get("/api/v3/alerts", WHOLE + "&status=raised")], root=tmp_path, start={"at": at, "restart": 1})
    seen.play(trace)
    assert raised(seen) == listed(answers(trace)[0])
    told_ends(seen.told)
    assert [step for step in seen.steps_told() if step[1] == "disk.root"] == [("disk_usage", "disk.root", "CLEAR", "CRITICAL")]


def test_rules_that_went_while_the_agent_was_away(rules, tmp_path):
    seen = Cloud()
    seen.play(rules([chart("disk.root", "/"), *KNOWN, run(60, {"disk.root": 95})], root=tmp_path, start={"save": 1}))
    (tmp_path / "cache/alerts.db").unlink()
    seen.play(rules([chart("disk.root", "/"), *KNOWN, run(LONG, {"disk.root": 95}), cloud("version")], NO_RULES, root=tmp_path,
                    start={"at": BEGIN + 60, "restart": 1}))
    assert seen.states() == [] and [step[-1] for step in seen.steps_told()] == ["CRITICAL", "CLEAR"]
    assert seen.told[-1][-1] == "The alert ended. "


def test_a_clock_that_is_set_back(rules):
    """Cloud ignores what is older than what it has."""
    trace = rules([chart("disk.root", "/"), *KNOWN, run(60, {"disk.root": 95}), {"do": "suspend", "seconds": -70}, file(NO_RULES),
                   {"do": "reload"}, run(200, {}), cloud("version")])
    seen = Cloud().play(trace)
    assert [step[-1] for step in seen.steps_told()] == ["CRITICAL", "CLEAR"]
    assert [entry["when"] - BEGIN for entry in seen.entries] == [10, 11]


def test_a_rule_that_went_before_cloud_asks(rules, tmp_path):
    """After a start, the Agent takes all as sent until Cloud asks for the alerts. People still hear of the end."""
    seen = Cloud()
    seen.play(rules([chart("disk.root", "/"), *KNOWN, run(60, {"disk.root": 95})], root=tmp_path, start={"save": 1}))
    *begin, stream = known(seen)
    seen.play(rules([chart("disk.root", "/"), *begin, run(120, {"disk.root": 95}), stream, run(LONG, {"disk.root": 95}), cloud("version")],
                    NO_RULES, root=tmp_path, start={"at": BEGIN + 60, "restart": 1}))
    assert seen.states() == [] and [step[-1] for step in seen.steps_told()] == ["CRITICAL", "CLEAR"]


def test_a_rule_that_goes_while_a_snapshot_is_due(rules):
    """What leaves the queue then counts as sent, so the alert is removed only after the snapshot, and Cloud hears of that."""
    trace = rules([chart("disk.root", "/"), *KNOWN, run(60, {"disk.root": 95}), run(60, {"disk.root": 10}), cloud("hold"), cloud("snapshot"),
                   file(NO_RULES), {"do": "reload"}, run(30, {}), cloud("hold", on=0), run(LONG, {}), cloud("version")])
    seen = Cloud().play(trace)
    assert [entry["status"] for entry in seen.entries] == ["CRITICAL", "CLEAR", "REMOVED"] and seen.snapshots == 1
    assert seen.states() == []


def test_an_older_agent_in_between(rules, tmp_path):
    """It takes the alerts for its own, and ends them at its start. This one raises them again."""
    seen = Cloud()
    seen.play(rules([chart("disk.root", "/"), *KNOWN, run(60, {"disk.root": 95}), cloud("version")], root=tmp_path, start={"save": 1}))
    with contextlib.closing(sqlite3.connect(tmp_path / "state.db")) as state, state:
        state.create_function("unixepoch", 0, lambda: BEGIN + 60)
        end = uuid.uuid4().bytes
        state.execute("""INSERT INTO health_log_detail (health_log_id, unique_id, alarm_id, alarm_event_id, updated_by_id, updates_id, when_key,
                      new_status, old_status, transition_id) SELECT health_log_id, 99, alarm_id, 2, 0, unique_id, ?, -2, new_status, ? FROM health_log_detail""",
                      (BEGIN + 60, end))
        state.execute("UPDATE health_log SET last_transition_id = ?", (end,))
        state.execute("UPDATE alert_version SET status = -2, unique_id = 99, version = ?", (BEGIN + 60,))
    seen.alerts.clear()
    seen.play(rules([chart("disk.root", "/"), *known(seen), run(60, {"disk.root": 95}), cloud("version")], root=tmp_path,
                    start={"at": BEGIN + 120, "restart": 1}))
    assert [step[-1] for step in seen.steps_told()] == ["CRITICAL", "CRITICAL"]


def test_the_numbers_of_an_older_agent(rules, tmp_path):
    """It took the alerts for its own, and its next alerts of health.d got the numbers after theirs."""
    charts, seen = [chart("disk.root", "/"), chart("disk.data", "/data"), chart("disk.home", "/home")], Cloud()
    seen.play(rules([charts[0], *KNOWN, run(60, {"disk.root": 95}), cloud("version")], alerts=OLD, root=tmp_path, start={"save": 1}))
    with contextlib.closing(sqlite3.connect(tmp_path / "state.db")) as state, state:
        (number,), = state.execute("SELECT alarm_id + 1 FROM health_log WHERE kind = 1")
        state.execute("UPDATE health_log_detail SET alarm_id = ? WHERE health_log_id IN (SELECT health_log_id FROM health_log WHERE kind IS NOT 1)",
                      (number,))
        state.execute("UPDATE health_log SET alarm_id = ? WHERE kind IS NOT 1", (number,))
    high = {"disk.root": 95, "disk.data": 95, "disk.home": 95}
    trace = rules([*charts, *known(seen), run(300, high), cloud("version"), get("/api/v3/alerts", WHOLE + "&status=raised")], alerts=OLD,
                  root=tmp_path, start={"at": BEGIN + 60, "restart": 1, "save": 1})
    seen.play(trace)
    assert raised(seen) == listed(answers(trace)[0]) and len(raised(seen)) == 6
    with contextlib.closing(sqlite3.connect(tmp_path / "state.db")) as state:
        numbers = state.execute("SELECT alarm_id, kind IS 1 FROM health_log WHERE alarm_id <> ?", (number,)).fetchall()
    assert len(numbers) == 5 and all((one > 2**31) == is_new for one, is_new in numbers)


def test_an_alert_of_health_d_takes_the_name(rules):
    """Cloud takes both for one, so what the first one leaves behind must not end the second."""
    same = OLD["old.conf"].replace("old_usage", "disk_usage")
    high = {"disk.root": 95}
    for until in (20, 60):
        trace = rules([chart("disk.root", "/"), *KNOWN, run(until, high), {"do": "file", "name": "old.conf", "text": same}, {"do": "reload"},
                       run(LONG, high), cloud("version"), run(LONG, high), cloud("version"), run(LONG, {"disk.root": 1}), cloud("version")])
        seen = Cloud().play(trace)
        told_ends(seen.told)
        # the end of the rule is said, and then the new alert is raised
        assert [step[-1] for step in seen.steps_told()][-1] == "CLEAR" and len(seen.told) <= 4
        assert seen.states() == [("unittest", "disk_usage", "disk.root", "CLEAR")]


@pytest.mark.parametrize("condition, end", [(" warn: $this > 90\n", "CLEAR"), ("", None)], ids=["has a limit", "only calculates"])
def test_an_alert_that_goes_back_to_health_d(rules, condition, end):
    """What Cloud last heard is of the alert in between, so it hears of the first one again although that did not change."""
    old = "template: disk_usage\n on: context.disk\n calc: $used\n every: 10s\n" + condition
    low, high = {"disk.root": 10}, {"disk.root": 95}
    trace = rules([chart("disk.root", "/"), *KNOWN, run(LONG, low), {"do": "file", "name": "old.conf"}, file(USAGE), {"do": "reload"},
                   run(60, high), file(NO_RULES), {"do": "file", "name": "old.conf", "text": old}, {"do": "reload"}, run(60, low), run(LONG, low), cloud("version")],
                  NO_RULES, alerts={"old.conf": old})
    seen = Cloud().play(trace)
    assert [step[-1] for step in seen.steps_told()] == ["CRITICAL", "CLEAR"]
    assert [state[-1] for state in seen.states()] == ([end] if end else [])


@pytest.mark.parametrize("is_new", (True, False), ids=["alerts.d", "health.d"])
def test_an_end_that_waits_for_cloud_over_a_restart(rules, tmp_path, is_new):
    high, seen = {"disk.root": 95}, Cloud()
    end = file(NO_RULES) if is_new else {"do": "file", "name": "old.conf"}
    seen.play(rules([chart("disk.root", "/"), *KNOWN, run(60, high), cloud("offline"), end, {"do": "reload"}, run(30, high)],
                    USAGE if is_new else NO_RULES, alerts={} if is_new else OLD, root=tmp_path, start={"save": 1}))
    assert seen.states()
    seen.play(rules([chart("disk.root", "/"), *known(seen), run(900, high), cloud("version")], NO_RULES, root=tmp_path,
                    start={"at": BEGIN + 150, "restart": 1}))
    assert seen.states() == []


def test_a_node_that_cloud_is_not_told_of_yet(rules, tmp_path):
    """Nothing is kept for Cloud before it is."""
    def rows(*steps):
        trace = rules([chart("disk.root", "/"), *steps, run(30, {"disk.root": 95})], root=tmp_path, start={"file": 1})
        assert len(list(scenario.records(trace, "alert_rule"))) <= 1
        with contextlib.closing(sqlite3.connect(tmp_path / "cache/netdata-meta.db")) as db:
            return [name for name, in db.execute("SELECT name FROM health_log WHERE kind = 1")]

    assert rows(cloud("know", only_ids=1)) == []
    assert rows(cloud("know")) == ["disk_usage"]


def test_a_node_that_is_away(rules):
    """The alerts of health.d wait for it. Those of alerts.d go on, and `no_data` is for this."""
    text = USAGE.replace('unit: "%"', 'unit: "%"\n        no_data: {warning: 1m}')
    web, there = {"do": "node", "node": "web"}, {"web:disk.web": 10}
    away = {"do": "online", "node": "web", "on": 0}
    trace = rules([web, {**chart("disk.web", "/"), "node": "web"}, *KNOWN, run(60, there), away, run(900, {}), cloud("version"),
                   {**away, "on": 1}, run(120, there), cloud("version")], text)
    seen = Cloud().play(trace)
    assert [step[-1] for step in seen.steps_told()] == ["WARNING", "CLEAR"]
    assert seen.told[0][0] < BEGIN + 60 + 900


def test_a_rule_of_the_dashboard(rules):
    """There is no file to edit. Cloud shows where the rule is from, and what the form says."""
    form = {"expr": "max(context_disk)", "warning": {"is": "above", "limit": 30}, "every": "10s"}
    trace = rules([chart("disk.root", "/"), *KNOWN, ask("add", ALL, form, name="mine"), run(30, {"disk.root": 50}), cloud("version"), cloud("configs")],
                  NO_RULES)
    seen = Cloud().play(trace)
    entry, = seen.entries
    assert (entry["name"], entry["status"], entry["conf_source"], entry["command"]) == ("mine", "WARNING", "dashboard", "")
    assert seen.configs[entry["config_hash"]]["warning_expr"] == "above: 30"


def test_a_snapshot(rules):
    """Cloud lost all, and gets all alerts of both kinds."""
    trace = rules([chart("disk.root", "/"), chart("disk.data", "/data"), *KNOWN, run(60, {"disk.root": 95, "disk.data": 10}),
                   cloud("check", versions=[0, 0]), run(30, {"disk.root": 95, "disk.data": 10}), cloud("version")], alerts=OLD)
    seen = Cloud().play(trace)
    assert seen.snapshots == 1 and len(seen.states()) == 4 and len(seen.told) == 2


def test_cloud_away_for_long(rules):
    """What was raised and ended meanwhile is no news, of both kinds."""
    trace = rules([chart("disk.root", "/"), chart("disk.data", "/data"), *KNOWN, run(60, {"disk.root": 10, "disk.data": 95}), cloud("offline"),
                   run(60, {"disk.root": 95, "disk.data": 95}), run(LONG, {"disk.root": 10, "disk.data": 10}), cloud("online"),
                   run(30, {"disk.root": 10, "disk.data": 10}), cloud("version")], alerts=OLD)
    seen = Cloud().play(trace)
    assert [step for step in seen.steps_told() if step[1] == "disk.root"] == []
    assert sorted(step[0] for step in seen.steps_told() if step[-1] == "CLEAR") == ["disk_usage", "old_usage"]
    assert {status for *_, status in seen.states()} == {"CLEAR"}


def test_an_ordinary_alert_that_comes_back(rules):
    """It is another alert then, with the same name and chart, so the end of the first must not end it."""
    text = "groups: [{name: g, interval: 10s, rules: [{alert: Full, expr: 'context_disk > 80'}]}]"
    for pause in (10, 20, 40, 590, 620, LONG):
        trace = rules([chart("disk.root", "/"), *KNOWN, run(60, {"disk.root": 95}), run(pause, {"disk.root": 10}), run(LONG, {"disk.root": 95}),
                       cloud("version"), run(2 * LONG, {"disk.root": 10}), cloud("version")], text)
        seen = Cloud().play(trace)
        told_ends(seen.told)
        assert seen.states() == [] and seen.told[-1][3] == "CLEAR", pause


OLD_RANDOM = {"old.conf": """
template: old_usage
      on: context.disk
    calc: $used
   every: 10s
    warn: $this > 60
    crit: $this > 80
"""}


@pytest.mark.parametrize("number", range(16))
def test_random_runs(request, rules, tmp_path, number):
    """Both kinds, two nodes, restarts, other rules, and a Cloud that is away at times. In the end it knows what the Agent shows."""
    rng = random.Random(f"{request.config.getoption('--seed')} cloud {number}")
    (node, *steps), text = random_run(rng)
    charts = [step for step in steps if step["do"] == "chart"]
    runs = [step for step in steps if step["do"] == "run"]
    seen, at = Cloud(), BEGIN
    parts = rng.randint(1, 4)
    for part in range(parts):
        last = part == parts - 1
        *begin, stream = known(seen) if part else KNOWN
        played = [node, *charts, *begin, *([run(rng.randint(1, 60), {})] if rng.random() < 0.4 else []), stream]
        for number_of_step, step in enumerate(rng.sample(runs, rng.randint(1, len(runs)))):
            chance = rng.random()
            if chance < 0.15:
                text = random_run(rng)[1]
                played += [file(text), {"do": "reload"}]
            elif chance < 0.3:
                played.append(cloud(rng.choice(("offline", "online"))))
            elif chance < 0.4:
                played.append(cloud("check", versions=[0, 0]))
            elif chance < 0.6 and number_of_step:
                played.append(rng.choice((cloud("refuse", after=rng.randint(0, 3), times=rng.choice((1, 5, 60))), cloud("offline", after=rng.randint(1, 3)),
                                          *[cloud("crash", after=rng.randint(1, 3))] * (not last))))
            played.append({**step, "set": {id: value for id, value in step["set"].items()}})
        if last:
            # what is gone needs two rounds: nobody waits for data, so it is the same for both. A node without any data is not evaluated.
            still = {id: rng.randint(0, 100) for id in sorted({id for one in runs for id in one["set"]})}
            played += [cloud("online"), cloud("refuse", times=0), run(2 * LONG, still), cloud("version"), cloud("configs"),
                       get("/api/v3/alerts", WHOLE + "&status=raised")]
        elif part and rng.random() < 0.5:
            played.append({"do": "crash"})
        trace = rules(played, text, alerts=OLD_RANDOM, start={"at": at, "save": 1, "restart": int(part > 0)}, root=tmp_path)
        at += sum(step.get("n", 0) for step in played)
        seen.play(trace)
    assert raised(seen) == listed(answers(trace)[0])
    # those of health.d end without a word when their rules are read again
    told_ends([one for one in seen.told if one[1][1] != "old_usage"])
    assert {entry["config_hash"] for entry in seen.alerts.values()} <= set(seen.configs)


def test_a_node_that_is_archived(rules, tmp_path):
    """The end of its alert waits while the node is archived. Nothing is sent of it then, and Cloud has it when the node is there again."""
    stream_conf(tmp_path)
    web, there = [connect("web"), chart("disk.root", "/", node="web")], {"web:disk.root": 95}
    trace = rules([chart("disk.data", "/data"), *web, *KNOWN, run(60, there), cloud("offline"), run(60, {"web:disk.root": 10}), disconnect("web"), {"do": "archive", "node": "web"}, cloud("online"),
                   run(LONG, {}), cloud("state"), *web, run(60, {"web:disk.root": 10}), cloud("snapshot"), run(20, {"web:disk.root": 10}), cloud("version")], root=tmp_path)
    seen = Cloud().play(trace)
    assert not [entry["sent"] - BEGIN for entry in seen.entries if 60 < entry["sent"] - BEGIN <= 120 + LONG]
    assert seen.steps_told() == [("disk_usage", "disk.root", "CLEAR", "CRITICAL"), ("disk_usage", "disk.root", "CRITICAL", "CLEAR")]


def test_silence_after_a_snapshot_that_broke_off(rules, tmp_path):
    """The snapshot is to be sent again, and the node goes before that. The alert about its silence does not wait for the node."""
    stream_conf(tmp_path)
    web = [connect("web"), chart("disk.root", "/", node="web")]
    trace = rules([chart("disk.data", "/data"), *web, *KNOWN, run(60, {"web:disk.root": 10}), cloud("refuse", times=5), cloud("snapshot"), run(1, {"web:disk.root": 10}), disconnect("web"), cloud("refuse", times=0),
                   {"do": "obsolete", "chart": "web:disk.root"}, run(LONG, {}), cloud("version")],
                  USAGE.replace('unit: "%"', 'unit: "%"\n        no_data: {critical: 5m}'), root=tmp_path)
    seen = Cloud().play(trace)
    assert seen.steps_told() == [("disk_usage", "disk.root", "CLEAR", "CRITICAL")], seen.states()


def test_an_end_while_no_snapshot_can_be_made(rules):
    """The queue is emptied for the snapshot, and nothing of it was sent: the end of the alert stays until Cloud has it."""
    fails = "CREATE TRIGGER fails BEFORE DELETE ON alert_version BEGIN SELECT RAISE(ABORT, 'a disk that is full'); END"
    trace = rules([chart("disk.root", "/"), *KNOWN, run(60, {"disk.root": 95}), {"do": "database", "sql": fails}, cloud("snapshot"), file(NO_RULES), {"do": "reload"}, run(60, {}),
                   {"do": "database", "sql": "DROP TRIGGER fails"}, run(5, {}), cloud("version"), run(LONG, {}), cloud("version")])
    seen = Cloud().play(trace)
    assert seen.steps_told() == [("disk_usage", "disk.root", "CLEAR", "CRITICAL"), ("disk_usage", "disk.root", "CRITICAL", "CLEAR")] and seen.states() == []
