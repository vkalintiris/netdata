# SPDX-License-Identifier: GPL-3.0-or-later
"""The rules of alerts.d on the configuration page of the dashboard: GET /api/v1/config, as the dashboard calls it."""

import json

import pytest

import scenario
from test_alert_rules import BEGIN, USAGE, chart, changes, problems, rules, run, write  # noqa: F401  rules is a fixture

ALL = "health:alert:rule"
DISK = ALL + ":disk_usage"
ROOT = chart("disk.root", "/")
NEW = {"expr": "max(context_disk)", "warning": {"is": "above", "limit": 30}, "every": "10s", "unit": "%"}


def ask(action, id=DISK, payload=None, name=None):
    step = {"do": "get", "path": "/api/v1/config", "query": f"action={action}&id={id}" + (f"&name={name}" if name else "")}
    return step if payload is None else {**step, "payload": payload if isinstance(payload, str) else json.dumps(payload)}


def tree():
    return {"do": "get", "path": "/api/v1/config", "query": "action=tree&path=/alerts/rules"}


def answers(trace):
    """(code, answer) of each request; the answer is an object when it is JSON."""
    def read(text):
        try:
            return json.loads(text)
        except ValueError:
            return text

    return [(r["code"], read(r["answer"])) for r in scenario.records(trace, "get")]


def jobs(answer):
    """What the page lists: the end of the id -> (type, status, source type, whether it can be removed)."""
    found = {}
    for paths in answer["tree"].values():
        for id, one in paths.items():
            found[id.removeprefix(ALL).lstrip(":")] = (one["type"], one["status"], one["source_type"], "remove" in one["cmds"])
    return found


def levels(trace):
    return [(name, start, end) for name, _, _, start, end, _ in changes(trace)]


def limits(trace, number=-1):
    form = answers(trace)[number][1]
    return form["warning"]["limit"], form["critical"]["limit"]


def test_what_the_page_shows(rules):
    trace = rules([ROOT, run(1, {"disk.root": 10}), tree(), ask("schema"), ask("get"), ask("schema", ALL), ask("get", ALL + ":none")])
    (_, listed), (_, schema), (_, form), (_, new), (none, _) = answers(trace)
    assert jobs(listed) == {"": ("template", "accepted", "internal", False), "disk_usage": ("job", "running", "user", False)}
    assert "a.yaml" in json.dumps(schema) and "expr" in json.dumps(new) and none == 400
    assert (form["warning"]["is"], form["warning"]["limit"], form["warning"]["clear"]) == ("above", 80, 70)


def test_the_form_of_each_answer(rules, tmp_path):
    """What the dashboard and Cloud rely on besides the text. A command that is not among those of the tree does not come to the rules."""
    for directory in "stock.d", "etc/alerts.d":
        (tmp_path / directory).mkdir(parents=True)
    (tmp_path / "etc/alerts.d/b.yaml").write_text(USAGE.replace("disk_usage", "of_package"))
    changes = ask("update", payload={"for": "5m"}), ask("disable"), ask("enable"), ask("add", ALL, NEW, "new"), ask("test", ALL, NEW, "other")
    trace = rules([ROOT, run(1, {"disk.root": 10}), ask("schema"), ask("get"),
                   ask("userconfig", ALL, {"for": "5m"}, "disk_usage"), *changes, ask("remove", ALL + ":new"), ask("restart"), tree()], root=tmp_path)
    *asked, listed = scenario.records(trace, "get")
    assert [(r["code"], r["type"], r.get("expires_in")) for r in asked] == [
        (200, "application/json", 0), (200, "application/json", 0), (200, "application/yaml", 0), (200, "application/json", 0),
        (298, "application/json", 0), *[(200, "application/json", 0)] * 4, (400, "application/json", None)]
    of_all = ["schema", "enable", "disable", "userconfig", "test"]
    found = {id: (set(one["cmds"]), one["status"], one["source_type"], one["source"]) for id, one in json.loads(listed["answer"])["tree"]["/alerts/rules"].items()}
    assert found.pop(ALL) == ({*of_all, "add"}, "accepted", "internal", "internal")
    assert {id: one[:3] for id, one in found.items()} == {
        DISK: ({*of_all, "get", "update", "remove"}, "running", "dyncfg"), ALL + ":of_package": ({*of_all, "get", "update"}, "running", "stock")}

    (tmp_path / "stock.d").rmdir()  # so those of the package are not wanted
    trace = rules([ROOT, run(1, {"disk.root": 10}), tree()], root=tmp_path, start={"at": BEGIN + 100})
    assert set(jobs(answers(trace)[-1][1])) == {"", "disk_usage"}


def test_a_change_is_used_at_once_and_lasts(rules, tmp_path):
    form = {"warning": {"is": "above", "limit": 40, "clear": 30}}
    trace = rules([ROOT, run(30, {"disk.root": 50}), ask("update", payload=form), run(12, {"disk.root": 50}), tree()], root=tmp_path)
    (code, _), (_, listed) = answers(trace)
    assert code == 200 and levels(trace) == [("disk_usage", "clear", "warning")]
    assert jobs(listed)["disk_usage"] == ("job", "running", "dyncfg", True)

    # a restart is no reason to tell it again
    trace = rules([ROOT, run(60, {"disk.root": 50}), ask("get"), tree()], root=tmp_path, start={"at": BEGIN + 100})
    assert levels(trace) == [] and limits(trace, 0) == (40, 90) and problems(trace) == []
    assert jobs(answers(trace)[1][1])["disk_usage"][2:] == ("dyncfg", True)

    # back to the file, now and after another restart
    trace = rules([ROOT, run(30, {"disk.root": 50}), ask("remove"), run(12, {"disk.root": 50}), tree(), ask("get")],
                  root=tmp_path, start={"at": BEGIN + 200})
    assert levels(trace) == [("disk_usage", "warning", "clear")] and limits(trace) == (80, 90)
    assert jobs(answers(trace)[1][1])["disk_usage"] == ("job", "running", "user", False)
    trace = rules([ROOT, run(30, {"disk.root": 50}), ask("get")], root=tmp_path, start={"at": BEGIN + 300})
    assert levels(trace) == [] and limits(trace) == (80, 90)


def test_an_unchanged_form_changes_nothing(rules, tmp_path):
    form = answers(rules([ROOT, run(1, {"disk.root": 10}), ask("get")]))[0][1]
    package = USAGE.replace("above: 90", "above: 85")
    trace = rules([ROOT, run(1, {"disk.root": 10}), ask("userconfig", payload=form, name="disk_usage"), ask("update", payload=form),
                   write("a.yaml", package), {"do": "reload"}, run(20, {"disk.root": 87}), ask("get")], root=tmp_path)
    (_, text), (code, _), _ = answers(trace)
    assert "Nothing differs" in text and code == 200
    assert levels(trace) == [("disk_usage", "clear", "critical")] and limits(trace) == (80, 85)


def test_an_emptied_field_is_not_silently_the_one_of_the_file(rules):
    form = answers(rules([ROOT, run(1, {"disk.root": 10}), ask("get")]))[0][1]
    clear, notify = json.loads(json.dumps(form)), {**form, "notify": ""}
    del clear["warning"]["clear"]
    trace = rules([ROOT, run(1, {"disk.root": 10}), ask("update", payload=clear), ask("update", payload=notify)])
    for word, (code, answer) in zip(("clear", "notify"), answers(trace), strict=True):
        assert code == 400 and word in answer["message"]


def test_an_update_of_the_package_keeps_what_the_user_changed(rules):
    form = answers(rules([ROOT, run(1, {"disk.root": 10}), ask("get")]))[0][1]
    form["for"] = "1m"
    trace = rules([ROOT, run(1, {"disk.root": 10}), ask("update", payload=form), write("a.yaml", USAGE.replace("above: 90", "above: 85")),
                   {"do": "reload"}, run(50, {"disk.root": 87}), ask("get"), run(60, {"disk.root": 87})])
    assert limits(trace) == (80, 85) and answers(trace)[-1][1]["for"] == "1m"
    change, = scenario.records(trace, "alert_rule")
    assert change["to"] == "critical" and change["now"] >= BEGIN + 60


def test_an_exception_for_some_labels(rules):
    form = {"exceptions": [{"labels": {"mount_point": "/data"}, "warning": {"is": "above", "limit": 40, "clear": 30}}]}
    values = {"disk.root": 50, "disk.data": 50}
    trace = rules([ROOT, chart("disk.data", "/data"), run(1, values), ask("update", payload=form), run(20, values), ask("get")])
    assert [(change[2], change[4]) for change in changes(trace)] == [("disk.data", "warning")]
    exception, = answers(trace)[-1][1]["exceptions"]
    assert exception["labels"] == {"mount_point": "/data"}


def test_a_new_alert(rules, tmp_path):
    name, id = "my alert: 50% \"full\"", ALL + ":my%20alert%3A%2050%25%20%22full%22"
    trace = rules([ROOT, run(1, {"disk.root": 50}), ask("add", ALL, {**NEW, "name": name}, id.removeprefix(ALL + ":")), run(20, {"disk.root": 50}),
                   tree(), ask("get", id)], root=tmp_path)
    (code, _), (_, listed), (_, form) = answers(trace)
    assert code == 200 and levels(trace) == [(name, "clear", "warning")]
    assert jobs(listed)[id.removeprefix(ALL + ":")][2:] == ("dyncfg", True) and form["expr"] == NEW["expr"]

    trace = rules([ROOT, run(30, {"disk.root": 50}), tree(), ask("remove", id), run(12, {"disk.root": 50}), tree()], root=tmp_path,
                  start={"at": BEGIN + 100})
    assert levels(trace) == [(name, "warning", "clear")] and set(jobs(answers(trace)[-1][1])) == {"", "disk_usage"}
    # who added it is known after the restart too
    before, after = (answer["tree"]["/alerts/rules"][id]["source"] for answer in (listed, answers(trace)[0][1]))
    assert before == after != ""
    trace = rules([ROOT, run(30, {"disk.root": 50}), tree()], root=tmp_path, start={"at": BEGIN + 200})
    assert levels(trace) == [] and set(jobs(answers(trace)[-1][1])) == {"", "disk_usage"}


def test_the_first_alert_of_all(rules):
    """Without any rule there is no next run, until somebody adds one."""
    trace = rules([ROOT, run(15, {"disk.root": 50}), ask("add", ALL, NEW, "new"), run(12, {"disk.root": 50})], "groups: []")
    assert levels(trace) == [("new", "clear", "warning")]


def test_while_the_agent_ends(rules, tmp_path):
    """Nothing runs any more, so also nothing is told or lost: the next Agent goes on."""
    trace = rules([ROOT, run(15, {"disk.root": 50}), {"do": "end_queries"}, ask("test", ALL, NEW, "new"), run(30, {"disk.root": 95})], root=tmp_path)
    (code, told), = answers(trace)
    assert code == 503 and told["message"] == "" and levels(trace) == []
    trace = rules([ROOT, run(15, {"disk.root": 95})], root=tmp_path, start={"at": BEGIN + 45})
    assert levels(trace) == [("disk_usage", "clear", "critical")]


def test_an_own_alert_whose_name_health_d_gets(rules, tmp_path):
    """Nobody can add it then, but the one that is there waits."""
    rules([ROOT, run(1, {"disk.root": 50}), ask("add", ALL, NEW, "new")], root=tmp_path)
    old = {"old.conf": "template: new\n on: context.disk\n calc: $used\n every: 10s\n warn: $this > 99\n"}
    trace = rules([ROOT, run(20, {"disk.root": 50}), ask("get", ALL + ":new"), {"do": "switch", "alert": "new", "on": 0}, run(20, {"disk.root": 50})],
                  root=tmp_path, start={"at": BEGIN + 100}, alerts=old)
    (code, form), = answers(trace)
    assert code == 200 and form["expr"] == NEW["expr"] and len(problems(trace)) == 1
    assert [(*level, r["now"] > BEGIN + 120) for level, r in zip(levels(trace), scenario.records(trace, "alert_rule"))] == [("new", "clear", "warning", True)]


def test_an_alert_that_is_switched_off(rules, tmp_path):
    high = {"disk.root": 95}
    trace = rules([ROOT, run(20, high), ask("disable"), run(20, high), tree()], root=tmp_path)
    assert levels(trace) == [("disk_usage", "clear", "critical"), ("disk_usage", "critical", "clear")]
    assert jobs(answers(trace)[-1][1])["disk_usage"][1] == "disabled"
    trace = rules([ROOT, run(20, high), {"do": "reload"}, run(20, high), ask("enable"), run(20, high)], root=tmp_path, start={"at": BEGIN + 100})
    assert levels(trace) == [("disk_usage", "clear", "critical")]
    assert [r["now"] > BEGIN + 140 for r in scenario.records(trace, "alert_rule")] == [True]


def test_all_alerts_switched_off(rules):
    high = {"disk.root": 95}
    trace = rules([ROOT, run(20, high), ask("disable", ALL), run(20, high), ask("enable", ALL), run(20, high)])
    assert [end for _, _, end in levels(trace)] == ["critical", "clear", "critical"]


def test_an_own_alert_that_is_switched_off(rules, tmp_path):
    """The page says so after a restart too, and for one that is added while all are off."""
    trace = rules([ROOT, run(1, {"disk.root": 50}), ask("add", ALL, NEW, "new"), ask("disable", ALL + ":new"), tree()], root=tmp_path)
    assert jobs(answers(trace)[-1][1])["new"][1] == "disabled"
    trace = rules([ROOT, run(20, {"disk.root": 50}), tree(), ask("disable", ALL), ask("add", ALL, NEW, "other"), tree()], root=tmp_path,
                  start={"at": BEGIN + 100})
    before, *_, after = [jobs(answer) for _, answer in answers(trace) if "tree" in answer]
    assert before["new"][1] == "disabled" and after["other"][1] == "disabled" and levels(trace) == []


@pytest.mark.parametrize("all_off", [False, True], ids=["itself", "with all others"])
def test_a_change_does_not_switch_an_alert_on(rules, tmp_path, all_off):
    high, off = {"disk.root": 95}, ALL if all_off else DISK
    change = {"warning": {"is": "above", "limit": 40, "clear": 30}}
    trace = rules([ROOT, run(20, high), ask("disable", off), run(20, high), ask("update", payload={"enabled": False}), ask("update", payload=change),
                   run(20, high), tree(), {"do": "reload"}, run(20, high), tree()], root=tmp_path)
    codes, listed = zip(*answers(trace))
    assert codes == (200 if all_off else 298, 298, 298, 200, 200)
    assert [jobs(answer)["disk_usage"][1] for answer in listed[3:]] == ["disabled"] * 2
    assert levels(trace) == [("disk_usage", "clear", "critical"), ("disk_usage", "critical", "clear")]

    # after a restart too, until somebody switches it on
    trace = rules([ROOT, run(20, high), tree(), ask("update", payload=change), run(20, high), ask("enable", off), run(20, high), ask("get")],
                  root=tmp_path, start={"at": BEGIN + 200})
    (_, listed), (code, _), (_, _), _ = answers(trace)
    assert code == 298 and jobs(listed)["disk_usage"][1] == "disabled" and limits(trace) == (40, 90)
    assert levels(trace) == [("disk_usage", "clear", "critical")]
    assert [r["now"] > BEGIN + 240 for r in scenario.records(trace, "alert_rule")] == [True]


def test_a_new_alert_below_alerts_that_are_off_never_runs(rules):
    """Not even in a run between its rules and what the page says about it."""
    high = {"disk.root": 95}
    steps = [ROOT, run(20, high), ask("disable", ALL), run(20, high), {"do": "when_changed", "alert": "new", "run": 1}, ask("add", ALL, NEW, "new")]
    trace = rules([*steps, run(20, high), tree(), ask("enable", ALL), run(20, high)])
    (_, _), (code, _), (_, listed), _ = answers(trace)
    assert code == 298 and jobs(listed)["new"][1] == "disabled"
    assert [(name, end) for name, _, end in levels(trace) if name == "new"] == [("new", "warning")]
    assert [r["now"] > BEGIN + 60 for r in scenario.records(trace, "alert_rule") if r["name"] == "new"] == [True]


def test_an_alert_that_is_as_in_its_file_again_stays_off_with_all_others(rules):
    high = {"disk.root": 95}
    trace = rules([ROOT, run(1, {"disk.root": 10}), ask("update", payload={"warning": {"is": "above", "limit": 40, "clear": 30}}), ask("disable", ALL), run(20, high),
                   ask("remove"), run(20, high), tree(), ask("enable", ALL), run(20, high), tree()])
    (_, _), (_, _), (code, _), (_, listed), _, (_, last) = answers(trace)
    assert code == 200 and [jobs(answer)["disk_usage"][1] for answer in (listed, last)] == ["disabled", "running"]
    assert levels(trace) == [("disk_usage", "clear", "critical")]
    assert [r["now"] > BEGIN + 40 for r in scenario.records(trace, "alert_rule")] == [True]


@pytest.mark.parametrize("before, after", [("enable", "disable"), ("disable", "enable")])
def test_all_alerts_are_switched_while_one_is_added(rules, before, after):
    """What somebody wants of all alerts holds for the new one too, although the page has already asked for what it said before."""
    high, is_on = {"disk.root": 95}, after == "enable"
    trace = rules([ROOT, run(1, high), ask(before, ALL), {"do": "when_changed", "alert": "new", "questions": [ask(after, ALL)]}, ask("add", ALL, NEW, "new"),
                   run(20, high), tree(), ask("disable" if is_on else "enable", ALL), run(20, high), tree()])
    *_, (code, _), (_, listed), _, (_, last) = answers(trace)
    assert code == (200 if is_on else 298)
    assert [jobs(answer)["new"][1] for answer in (listed, last)] == (["running", "disabled"] if is_on else ["disabled", "running"])
    found = [(end, r["now"] > BEGIN + 21) for (name, _, end), r in zip(levels(trace), scenario.records(trace, "alert_rule")) if name == "new"]
    assert found == ([("warning", False), ("clear", True)] if is_on else [("warning", True)])


def test_a_name_that_dyncfg_cannot_store(rules):
    """It can only be changed in the file; the page would say that it is off, until a restart."""
    name, id = "\u03b1" * 50, "%CE%B1" * 50
    text = USAGE.replace("alert: disk_usage", f"alert: {name}")
    trace = rules([ROOT, run(20, {"disk.root": 95}), ask("disable", ALL + ":" + id), run(20, {"disk.root": 95}), tree()], text)
    (code, answer), (_, listed) = answers(trace)
    assert code == 500 and "nothing was changed" in json.dumps(answer) and jobs(listed)[id][1] == "running"
    assert [end for _, _, end in levels(trace)] == ["critical"]


def test_an_update_of_the_package_does_not_switch_an_alert_on(rules):
    """A level of the user that the new file has no place for is passed over, and nothing else."""
    form = answers(rules([ROOT, run(1, {"disk.root": 10}), ask("get")]))[0][1]
    form["enabled"], form["warning"]["clear"] = False, 75
    trace = rules([ROOT, run(1, {"disk.root": 10}), ask("update", payload=form), write("a.yaml", USAGE.replace("above: 80, clear: 70", "above: 60, clear: 50")),
                   {"do": "reload"}, run(60, {"disk.root": 95}), tree()])
    assert levels(trace) == [] and jobs(answers(trace)[-1][1])["disk_usage"][1] == "disabled"


def test_an_alert_that_the_file_has_off(rules):
    trace = rules([ROOT, run(1, {"disk.root": 95}), ask("enable"), ask("update", payload={"enabled": True}), run(20, {"disk.root": 95})],
                  USAGE.replace("        unit:", "        enabled: false\n        unit:"))
    (enable, _), (update, _) = answers(trace)
    assert (enable, update) == (298, 200) and levels(trace) == [("disk_usage", "clear", "critical")]


def test_a_file_that_switches_its_alert_on(rules):
    off = USAGE.replace("        unit:", "        enabled: false\n        unit:")
    trace = rules([ROOT, run(1, {"disk.root": 95}), tree(), {"do": "reload"}, tree(), write("a.yaml", USAGE), {"do": "reload"},
                   run(20, {"disk.root": 95}), tree()], off)
    assert [jobs(answer)["disk_usage"][1] for _, answer in answers(trace)] == ["disabled", "disabled", "running"]
    assert levels(trace) == [("disk_usage", "clear", "critical")]


@pytest.mark.parametrize("step, says", [
    (ask("update", payload="{"), ""),
    (ask("update", payload={"for": "5 minutes"}), "for"),
    (ask("update", payload={"warning": {"is": "above"}}), "limit"),
    (ask("update", payload={"warnin": {"is": "above", "limit": 5}}), "warnin"),
    (ask("update", payload={"warning": {"is": "above", "limit": 50, "clear": 60}}), "clear"),
    (ask("add", ALL, {**NEW, "expr": "max("}, "new"), "expr"),
    (ask("add", ALL, {"warning": {"is": "above", "limit": 5}}, "new"), "expr"),
    (ask("add", ALL, NEW, "disk_usage"), "exists"),
    (ask("add", ALL, NEW, "old_usage"), "old_usage"),
    (ask("add", ALL, NEW, "a%62"), "write the name as ab"),
    (ask("add", ALL, NEW, "n" * 300), "nothing was changed"),
    (ask("update", payload={"exceptions": [{"labels": {"mount_point": "/"}, "warning": {"limit": 40, "clear": 30}}]}), "say what the value is"),
    (ask("userconfig", ALL, {**NEW, "annotations": {"summary": "{{ " + "(" * 20000 + "1" + ")" * 20000 + " }}"}}, "new"), "nested too deep"),
    (ask("update", payload={"exceptions": [{"labels": {str(n): "" for n in range(60000)}}]}), "larger than"),
], ids=str)
def test_what_is_refused(rules, step, says):
    old = {"old.conf": "template: old_usage\n on: context.disk\n calc: $used\n every: 10s\n warn: $this > 99\n"}
    trace = rules([ROOT, run(1, {"disk.root": 10}), step, tree(), ask("get")], alerts=old)
    (code, answer), (_, listed), _ = answers(trace)
    assert code >= 400 and says in json.dumps(answer), answer
    assert set(jobs(listed)) == {"", "disk_usage"} and limits(trace) == (80, 90)


def test_a_file_that_no_longer_has_the_alert(rules, tmp_path):
    form = {"warning": {"is": "above", "limit": 40, "clear": 30}}
    trace = rules([ROOT, run(1, {"disk.root": 10}), ask("update", payload=form), write("a.yaml"), {"do": "reload"},
                   run(20, {"disk.root": 50}), tree(), write("a.yaml", USAGE), {"do": "reload"}, run(20, {"disk.root": 50}), ask("get")],
                  root=tmp_path)
    assert jobs(answers(trace)[1][1])["disk_usage"] == ("job", "orphan", "dyncfg", True)
    assert levels(trace) == [("disk_usage", "clear", "warning")] and limits(trace) == (40, 90)


def test_a_change_is_tried_before_it_is_made(rules):
    values = [run(300, {"disk.root": value}) for value in (50, 10, 50)]
    trace = rules([ROOT, *values, ask("test", payload={"warning": {"is": "above", "limit": 40, "clear": 30}}), ask("get"),
                   ask("test", ALL, NEW, "new"), ask("test", payload={"for": "x"})])
    (code, told), _, (new, told_new), (wrong, _) = answers(trace)
    assert code == 200 and "raised 2 times" in json.dumps(told) and "Without it: never raised" in json.dumps(told), told
    assert new == 200 and "raised 2 times" in json.dumps(told_new) and "Without" not in json.dumps(told_new), told_new
    assert wrong == 400 and levels(trace) == [] and limits(trace, 1) == (80, 90)
