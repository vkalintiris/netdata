# SPDX-License-Identifier: GPL-3.0-or-later
"""The log of the alerts of health.d in memory and in the tables, with the real metadata thread, which the other tests do not have.

That thread writes the rows that arise outside of a pass: a chart is made or deleted, a node leaves. Until then they wait, and the node is not evaluated.
With `metasync: steps` it writes only at the steps `metasync`, so each run is the same, and is compared as in test_outside.py. What a case shows is asserted
too, so that `--update` cannot store a mistake.
"""

import collections
import itertools
import json
import random
import re
import sqlite3
import subprocess
import time
import uuid
from pathlib import Path

import pytest

import outside
import random_engine
import scenario
from cloud import Cloud
from test_behaviors import START, alert
from test_outside import KNOWN, LEVELS, chart, check_all, config, form, left, values
from test_reference_readers import agents, one_after_another  # noqa: F401

DAY = 86400
SAVE = {"do": "metasync"}
LOG = {"do": "log"}
STEPS = {"do": "start", "metasync": "steps"}
KINDS = "entry", "notify", "metasync", "disconnected", "gone_node", "log", "in_memory", "saved", "cloud", "cloud_version", "loaded"
ONE = alert("one", "calc: $value", *LEVELS)
TWO = alert("two", "calc: $value", *LEVELS, on="test.context", kind="template")
STREAM = """[health-trace]
    type = api
    enabled = yes
    postpone alerts on connect = 0
"""
STATUS = {-2: "REMOVED", -1: "UNDEFINED", 0: "UNINITIALIZED", 1: "CLEAR", 3: "WARNING", 4: "CRITICAL"}
FLAG_FAILED, FLAG_RUN = 1 << 3, 1 << 2


def free(id):
    return {"do": "free", "chart": id}


def connect(node="child"):
    return {"do": "connect", "node": node, "labels": {}}


def disconnect(node="child"):
    return {"do": "disconnect", "node": node}


def when_told(alert, *steps):
    return {"do": "when_told", "alert": alert, "steps": steps}


def refuse(what):
    return {"do": "database", "refuses": what}


def pause(seconds):
    return {"do": "run", "n": seconds}


def stream_conf(root, more=""):
    (root / "etc").mkdir(exist_ok=True)
    (root / "etc/stream.conf").write_text(STREAM + more)


def read_log(database):
    """The transitions of alerts, and the alerts."""
    with sqlite3.connect(f"file:{database}?mode=ro", uri=True) as db:
        db.row_factory = sqlite3.Row
        rows = [dict(row) for row in db.execute("SELECT l.host_id, l.name, l.chart, d.* FROM health_log_detail d JOIN health_log l USING (health_log_id) ORDER BY d.rowid")]
        alerts = [dict(row) for row in db.execute("SELECT * FROM health_log ORDER BY health_log_id")]
    return rows, alerts


def assert_whole(rows, alerts):
    """What holds in the tables at any time: a transition is there once, and the newest one of an alert is known as its last."""
    assert len({r["transition_id"] for r in rows}) == len(rows), "a transition was written twice"
    for one in alerts:
        own = [r for r in rows if r["health_log_id"] == one["health_log_id"]]
        if own:
            newest = max((r["when_key"], r["unique_id"]) for r in own)
            # two may have this number: when a run was killed before its definitions were saved, the driver begins with the same numbers again
            assert one["last_transition_id"] in [r["transition_id"] for r in own if (r["when_key"], r["unique_id"]) == newest], f"not the last transition of {one['name']} of {one['chart']}"


class Seen:
    """What the last run left, for the assertions of a case. Times are seconds since its start, and an alert is (node, name, chart)."""

    def __init__(self, root, program_runs):
        self.root, self.start = root, START + 100_000 * (program_runs - 1)
        self.records = list(scenario.records(root / "trace.jsonl"))
        self.rows, self.alerts = read_log(root / "state.db")
        self.names = {r["a"]: ("child" if r["a"] >= 1_000_000 else "parent", r["name"], r["chart"]) for r in self.records if r["r"] in ("entry", "loaded") and "name" in r}
        # for each step `log`: what is in memory, and what is in the tables, as (alert, status, time)
        self.logs, is_log = [], False
        for r in self.records:
            if r["r"] == "log":
                self.logs.append(([], []))
                is_log = True
            elif r["r"] == "log_ends":
                is_log = False
            elif r["r"] in ("in_memory", "saved") and is_log:
                self.logs[-1][r["r"] == "saved"].append((self.names.get(r["a"]), r["status"], r["when"] - self.start))

    def times(self, kind):
        """The Unix times of the records of a kind."""
        return [r["now"] for r in self.records if r["r"] == kind]

    def entries(self, *alert):
        """(status, time) of each transition of an alert, as the engine made them."""
        return [(r["to"], r["when"] - self.start) for r in self.records if r["r"] == "entry" and self.names[r["a"]] == alert]

    def saved(self, *alert):
        """The same, as the tables have them at the end."""
        host = {r["alarm_id"]: self.names.get(r["alarm_id"] - 1_000_000_000) for r in self.rows}
        return [(STATUS[r["new_status"]], r["when_key"] - self.start) for r in sorted(self.rows, key=lambda r: r["unique_id"]) if host[r["alarm_id"]] == alert]

    def evaluated(self):
        """The times at which an alert was evaluated."""
        now, times = 0, set()
        for r in self.records:
            now = r["now"] - self.start if r["r"] == "pass" else now
            if r["r"] == "eval":
                times.add(now)
        return times

    def outcomes(self, *alert):
        """What became of the messages: (status, outcome)."""
        about = {r["e"]: (self.names[r["a"]], r["to"]) for r in self.records if r["r"] == "entry"}
        return [(about[r["e"]][1], r["outcome"]) for r in self.records if r["r"] == "notify" and about.get(r["e"], ("",))[0] == alert]


# Health looks at a node again within ten seconds, also at one that waited: a part of a case takes longer, so that each has a pass.
PART = 12


def chart_goes(root):
    """The rows of a deleted chart wait for the metadata thread, and the node with them. So do those of a new chart, and of an alert that is switched off."""
    steps = [STEPS, chart(), chart("test.b"), values(PART, a=10, b=10), SAVE, values(PART, a=100, b=10), free("test.b"), values(PART, a=10), LOG, SAVE, LOG, values(PART, a=10),
             chart("test.b"), values(PART, a=100, b=100), SAVE, values(PART, a=100, b=100), {"do": "switch", "alert": "two", "on": 0}, values(PART, a=10, b=10), SAVE, values(PART, a=10, b=10),
             {"do": "switch", "alert": "two", "on": 1}, values(PART, a=10, b=10), SAVE, values(PART, a=10, b=10), LOG]

    def expect(seen):
        gone = ("parent", "two", "test.b"), "REMOVED", 24
        assert gone in seen.logs[0][0] and gone not in seen.logs[0][1] and gone in seen.logs[1][1]
        # the value fell at 25, but the node had to wait until the rows were written at 36
        assert not seen.evaluated() & set(range(25, 37))
        assert [status for status, when in seen.entries("parent", "one", "test.a") if 36 < when <= 48] == ["CLEAR"]

    return [steps], [ONE, TWO], expect


def node_goes(root):
    """A child leaves: its rows are written while it is offline, also when it is archived before that. When it returns, its alerts are the same as before."""
    stream_conf(root)
    steps = [STEPS, chart(), connect(), chart(node="child"), values(PART, a=10, child__a=10), SAVE, values(PART, a=10, child__a=100), disconnect(), values(PART, a=100), LOG, SAVE, LOG,
             connect(), chart(node="child"), values(PART, a=100, child__a=100), SAVE, values(PART, a=10, child__a=1000), disconnect(), values(150, a=10), SAVE, values(PART, a=10), SAVE, LOG,
             connect(), chart(node="child"), values(PART, a=10, child__a=10), SAVE, values(PART, a=10, child__a=100), LOG]

    def expect(seen):
        child = "child", "two", "test.a"
        first, second = [(child, "REMOVED", when) for when in (24, 60)]
        assert first in seen.logs[0][0] and first not in seen.logs[0][1] and first in seen.logs[1][1], "the row of an offline node"
        assert not [one for one in seen.logs[2][0] if one[0][0] == "child"], "the log of an archived node is still in memory"
        assert second in seen.logs[2][1], "the row of an archived node"
        assert ("WARNING", 25) in seen.entries("parent", "one", "test.a"), "the other node had to wait"
        # by the tables, since the log in memory went
        assert len([one for one in seen.alerts if one["name"] == "two"]) == 2, "the alert has another number after its node was away"

    return [steps], [ONE, TWO], expect, "[db]\n    cleanup orphan hosts after = 1m\n"


def refused_and_archived(root, last):
    """The database refuses the last events of a child, which is archived too. They get their rows when it is back."""
    stream_conf(root)
    steps = [STEPS, chart(), connect(), chart(node="child"), values(PART, a=10, child__a=100), SAVE, refuse("writes"), disconnect(), *last, values(PART, a=10), refuse("nothing"), values(PART, a=100), SAVE, LOG,
             connect(), chart(node="child"), values(PART, a=10, child__a=10), SAVE, LOG]

    def expect(seen):
        without, whole = ([status for (*who, _), status, _ in tables if who == ["child", "one"]] for _, tables in seen.logs)
        assert without == ["UNINITIALIZED", "REMOVED", "UNINITIALIZED", "WARNING"] and whole == [*without, "REMOVED", "UNINITIALIZED", "CLEAR"], (without, whole)

    return [steps], [ONE, TWO], expect


ARCHIVE = {"do": "archive", "node": "child"}


def archived_while_refused(root):
    return refused_and_archived(root, [ARCHIVE, SAVE])


def health_waits(root):
    """Rows are written also while the Agent has other work, and health waits."""
    steps = [STEPS, chart(), chart("test.b"), values(PART, a=10, b=100), SAVE, values(PART, a=10, b=100), {"do": "busy", "on": 1}, free("test.b"), values(PART, a=100), LOG, SAVE, LOG, values(PART, a=100),
             {"do": "busy", "on": 0}, values(PART, a=100)]

    def expect(seen):
        gone = ("parent", "two", "test.b"), "REMOVED", 24
        assert gone not in seen.logs[0][1] and gone in seen.logs[1][1]
        assert not seen.evaluated() & set(range(26, 48))
        assert "WARNING" in dict(seen.entries("parent", "one", "test.a"))

    return [steps], [ONE, TWO], expect


def snapshot(root):
    """Cloud asks for all alerts right after a chart is deleted, and gets them without those of the chart, for its rows are written first.
    Then the same with a chart that is deleted while a message is sent."""
    # a sum that is not that of the Agent, so it sends a snapshot
    ask, sums = {"do": "cloud", "what": "check", "versions": [2]}, {"do": "cloud", "what": "version"}
    steps = [STEPS, chart(), chart("test.b"), chart("test.c"), *KNOWN, values(PART, a=10, b=10, c=10), SAVE, values(700, a=100, b=100, c=100), free("test.b"), ask, values(PART, a=100, c=100), SAVE,
             values(700, a=100, c=100), sums, when_told("one", free("test.c"), ask), values(PART, a=10), SAVE, values(700, a=10), sums]

    def expect(seen):
        cloud, sent = Cloud(), []
        for r in seen.records:
            if r["r"].startswith("cloud"):
                before = cloud.snapshots
                cloud.play_one(r)
                if cloud.snapshots > before:
                    sent.append((r["now"] - seen.start, sorted(chart for _, _, chart in cloud.alerts)))
        assert [charts for _, charts in sent] == [["test.a", "test.a", "test.c"], ["test.a", "test.a"]]
        assert sent[0][0] > 12 + 700 + 12 and sent[1][0] > 2 * (12 + 700), "a snapshot was made before the rows were written"

    return [steps], [ONE, TWO], expect


def told_to_cloud(root):
    """Cloud hears of the end of alerts whose chart was deleted, though the metadata thread writes their rows."""
    steps = [STEPS, chart(), chart("test.b"), *KNOWN, values(PART, a=10, b=10), SAVE, values(700, a=100, b=100), free("test.b"), values(PART, a=100), SAVE, values(700, a=100)]

    def expect(seen):
        cloud = Cloud().play(seen.root / "trace.jsonl")
        assert not cloud.snapshots, "a snapshot would have the end even if nobody had told of it"
        assert {(name, chart) for _, name, chart in cloud.alerts} == {("one", "test.a"), ("two", "test.a")}, cloud.states()

    return [steps], [ONE, TWO], expect


def snapshot_after_disconnect(root):
    """Cloud asks for all alerts right after a node disconnects. The snapshot comes after its rows are written; that of a child when it is there again."""
    stream_conf(root)
    ask = {"do": "cloud", "what": "check", "versions": [2, 2]}
    steps = [STEPS, chart(), connect(), chart(node="child"), *KNOWN, values(PART, a=100, child__a=100), SAVE, values(700, a=100, child__a=1000), {"do": "disconnect"}, disconnect(), ask, values(PART, a=100), LOG, SAVE, LOG,
             values(PART, a=100), SAVE, values(100, a=100), {"do": "cloud", "what": "version"}, connect(), chart(node="child"), values(PART, child__a=1000), SAVE, values(700, a=10, child__a=10), {"do": "cloud", "what": "version"}]

    def expect(seen):
        rows, asked = 0, seen.times("disconnected")[0]
        for r in seen.records:
            rows += r["r"] == "metasync" and r["now"] > asked
            assert r.get("name") != "AlarmSnapshot" or rows, "a snapshot was made before the rows were written"
        assert ("REMOVED", 712) in [one[1:] for one in seen.logs[1][1] if one[0] == ("child", "two", "test.a")]
        cloud = Cloud().play(seen.root / "trace.jsonl")
        # the first node is there again at once, with new rows that waited for the second scan
        assert [r["now"] - seen.start for r in seen.records if r.get("name") == "AlarmSnapshot"][0] < 760
        assert cloud.snapshots == 2 and {status for *_, status in cloud.states()} == {"CLEAR"}, cloud.states()

    return [steps], [ONE, TWO], expect


def end_of_agent(root):
    """Rows that wait when the Agent ends are lost. The next start ends these alerts itself, and finds their numbers."""
    first = [STEPS, chart(), chart("test.b"), values(PART, a=10, b=10), SAVE, values(PART, a=100, b=100), free("test.b"), values(3, a=10)]
    second = [STEPS, chart(), LOG, values(PART, a=100), SAVE, values(PART, a=100), chart("test.b"), values(PART, a=100, b=1000), SAVE, values(PART, a=100, b=1000), LOG]

    def expect(seen):
        b = [(STATUS[r["new_status"]], r["when_key"] - START) for r in seen.rows if r["chart"] == "test.b"]
        assert [status for status, _ in b if status in ("WARNING", "CRITICAL")], b
        assert ("REMOVED", 24) not in b and [when for status, when in b if status == "REMOVED" and when >= 100_000], b
        assert len(seen.alerts) == 3, "an alert got another number"

    return [first, second], [ONE, TWO], expect


def late(root):
    """A row that is written after a newer one of the same alert does not become the last one: the rows of a new chart wait while the first pass writes its own.
    The run ends right after, since the next change would hide a mistake."""
    steps = [STEPS, chart(), values(PART, a=100), LOG, SAVE]

    def expect(seen):
        for name in "one", "two":
            rows = [(r["unique_id"], STATUS[r["new_status"]]) for r in seen.rows if r["name"] == name]
            assert max(rows)[1] == "WARNING" and rows[-1] != max(rows), f"nothing was written late: {rows}"

    return [steps], [ONE, TWO], expect


def goes_when_told(root):
    """The chart of an alert goes, and its rows are written, while others of the same pass are told: reminders, whose rows come with their messages."""
    reminded = [alert(name, "calc: $value", *LEVELS, "repeat: warning 5s", on=on) for name, on in (("first", "test.a"), ("second", "test.b"))]
    steps = [STEPS, chart(), chart("test.b"), values(PART, a=100, b=100), SAVE, values(PART, a=100, b=100), when_told("first", free("test.b"), SAVE, LOG), values(PART, a=100), LOG, SAVE,
             chart("test.b"), values(PART, a=100, b=100), SAVE, values(PART, a=100, b=100), when_told("second", free("test.a"), SAVE, LOG), values(PART, b=100), LOG, SAVE, values(PART, b=100), LOG]

    def expect(seen):
        assert "REMOVED" in dict(seen.saved("parent", "second", "test.b")) and "REMOVED" in dict(seen.saved("parent", "first", "test.a"))

    return [steps], [TWO, *reminded], expect


def ids_from_tables(root):
    """The log of the first run has definitions that are not there, so it is not read at the next start: an alert gets its number from the tables, and a new
    alert one that no other has."""
    def lose_definitions(root):
        with sqlite3.connect(root / "state.db") as db:
            db.execute("UPDATE health_log SET config_hash_id = zeroblob(16)")
        db.close()
        return []

    first = [STEPS, chart(), chart("test.b"), values(PART, a=100, b=10), SAVE]
    second = [lose_definitions, STEPS, chart("test.c"), chart(), chart("test.b"), values(PART, a=1000, b=10, c=100), SAVE, values(PART, a=1000, b=10, c=100), LOG]

    def expect(seen):
        assert len({one["alarm_id"] for one in seen.alerts}) == len(seen.alerts) == 3 + (seen.start > START), "two alerts have one number"
        assert len({r["unique_id"] for r in seen.rows}) == len(seen.rows), "two transitions have one number"
        assert not [r for r in seen.records if r["r"] == "loaded"]

    return [first, second], [ONE, TWO], expect


def retention(root):
    """Replaced transitions go after the time that netdata.conf says, those of a child after that of stream.conf. The last one of an alert stays. In memory
    only reminded ones stay so long."""
    stream_conf(root, "    health log retention = 3d\n")
    reminded = alert("reminded", "calc: $value", *LEVELS, "repeat: warning 2s", on="test.context", kind="template")
    both = [values(PART, a=n, child__a=n) for n in (100, 10, 1000, 10)]
    steps = [STEPS, chart(), connect(), chart(node="child"), values(PART, a=10, child__a=10), SAVE, *both, SAVE, LOG,
             # the first clean-up is half an hour after the first scan
             pause(2000), SAVE, LOG, {"do": "suspend", "seconds": DAY + 600}, pause(70), SAVE, LOG, {"do": "suspend", "seconds": 2 * DAY + 3600}, pause(70), SAVE, LOG]

    def expect(seen):
        for node, kept in (("parent", 2), ("child", 3)):
            sizes = []
            for number, log in enumerate(seen.logs):
                memory, tables = ([one for one in part if one[0][0] == node] for part in log)
                last = {one[0] for one in tables}
                assert len(last) == 3, "an alert lost its last transition"
                assert (len(tables) > len(last)) == (number < kept), f"the rows of {node} at the step {number}: {tables}"
                sizes.append(len(memory))
            assert sizes[kept - 1] > sizes[kept] == 3, f"the entries of {node} in memory: {sizes}"

    return [steps], [ONE, TWO, reminded], expect, "[health]\n    health log retention = 1d\n"


def absent(root):
    """After a start nobody knows how long the history of a child is kept before it connects. It is not cleaned as that of the Agent."""
    stream_conf(root, "    health log retention = 3d\n")
    first = [STEPS, chart(), connect(), chart(node="child"), *(step for n in (10, 100, 10, 1000, 10) for step in (values(PART, a=n, child__a=n), SAVE))]
    second = [STEPS, {"do": "load_nodes"}, chart(), values(PART, a=10), SAVE, pause(2000), SAVE]

    def expect(seen):
        old = collections.Counter(row["host_id"] for row in seen.rows if row["when_key"] < seen.start)
        agent = {row["host_id"] for row in seen.rows if row["when_key"] >= seen.start}
        assert len(agent) == 1 and not old.keys() & agent, "the old history of the Agent is still there"
        assert len(old) == 1 and min(old.values()) >= 10, f"the history of the child is gone: {old}"

    return [first, second], [ONE, TWO], expect, "[health]\n    health log retention = 1d\n"


def sent_long_ago(root):
    """What the last message of an alert said counts for as long as its transition is kept. People are told again after that, also by an Agent that ran all the time."""
    gap = alert("gap", "calc: $value", "every: 1s", "warn: ($this == 0) ? (nan) : ($this > 5)", "crit: ($this == 0) ? (nan) : ($this > 50)")
    steps = [STEPS, chart(), values(PART, a=10), SAVE]
    for value in 10, 1000, 0, 1000, 0:
        steps += [values(PART, a=value), SAVE]
    steps += [pause(2000), SAVE, LOG, {"do": "suspend", "seconds": DAY + 3600}, pause(70), SAVE, LOG, values(PART, a=1000), SAVE]

    def expect(seen):
        assert [any(one[1] == "CRITICAL" for one in tables) for _, tables in seen.logs] == [True, False]
        raised = [why for status, why in seen.outcomes("parent", "gap", "test.a") if status == "CRITICAL"]
        assert raised == ["sent", "same as the last one sent", "sent"]

    return [steps], [gap], expect, "[health]\n    health log retention = 1d\n"


def in_use(root):
    """The clean-up of an old transition comes while its message is sent. It stays in memory, since its script runs."""
    slow = alert("slow", "calc: $value", *LEVELS, "delay: up 30h max 40h")
    steps = [STEPS, chart(), chart("test.b"), values(PART, a=10, b=10), SAVE, values(PART, a=1000, b=10), LOG, SAVE, {"do": "suspend", "seconds": 30 * 3600}, values(PART, b=10),
             when_told("slow", free("test.a"), SAVE, LOG), values(70, b=10), LOG, SAVE, values(PART, b=10), SAVE, LOG]

    def expect(seen):
        old = next(one for one in seen.logs[0][0] if one[0] == ("parent", "slow", "test.a") and one[1] == "CRITICAL")
        assert old in seen.logs[1][0] and old not in seen.logs[1][1], "an entry in use was cleaned, or its row was not"
        assert old not in seen.logs[-1][0]
        assert ("CRITICAL", "sent") in seen.outcomes("parent", "slow", "test.a")

    return [steps], [slow, TWO], expect, "[health]\n    health log retention = 1d\n"


def refused(what):
    def case(root):
        """The database refuses to write for a while, as on a full disk. Nobody waits, and messages are sent, also a CLEAR after a CRITICAL
        that was not saved. The rows that were refused are written with the first pass after it, without a new change of the alerts."""
        slow = alert("slow", "calc: $value", *LEVELS, "delay: up 12s")
        # many alerts, for a table that may not grow has room for some rows
        many = [f"c{n}" for n in range(20)]
        steps = [STEPS, chart(), chart("test.b"), *(chart(f"test.{id}") for id in many), values(PART, a=10, b=10, **{id: 10 for id in many}), SAVE, values(PART, a=10), LOG, refuse(what),
                 *(values(PART, a=n, b=n, **{id: n for id in many}) for n in (100, 1000, 10, 100)), LOG,
                 free("test.b"), values(PART, a=100), SAVE, values(PART, a=1000), LOG, refuse("nothing"), values(PART, a=1000), LOG, values(PART, a=100), SAVE, values(PART, a=1000), values(PART, a=10), LOG]

        def expect(seen):
            made = [status for status, _ in seen.outcomes("parent", "one", "test.a")][1:]
            assert made == ["WARNING", "CRITICAL", "CLEAR", "WARNING", "CRITICAL", "WARNING", "CRITICAL", "CLEAR"]
            sent = [status for status, outcome in seen.outcomes("parent", "one", "test.a") if outcome == "sent"]
            assert sent == made
            rows = [len(tables) for _, tables in seen.logs]
            assert rows[1] - rows[0] < 4 * 23, "nothing was refused"
            for memory, tables in seen.logs[3:]:
                assert set(memory) <= set(tables), "a row that was refused is missing"
            assert seen.saved("parent", "one", "test.a") == seen.entries("parent", "one", "test.a")

        return [steps], [ONE, TWO, slow], expect

    case.__name__ = f"refused_{what}"
    return case


def before_messages(root):
    """A transition is in the tables before its message goes, and so is what it replaces."""
    charts = ["a", "b", "c"]
    # the newest is told first: nothing of the pass may be missing then
    steps = [STEPS, *(chart(f"test.{id}") for id in charts), values(PART, a=10, b=10, c=10), SAVE, values(PART, a=10),
             *(step for n in (100, 1000, 10) for step in (when_told("two", LOG), values(3, a=n, b=n, c=n)))]

    def expect(seen):
        assert len(seen.logs) == 3
        for memory, tables in seen.logs:
            assert {one for one in memory} <= set(tables), "a message went before the rows of its pass"
        replaced = 0
        for start in (at for at, r in enumerate(seen.records) if r["r"] == "log"):
            step = itertools.takewhile(lambda r: r["r"] != "log_ends", seen.records[start:])
            by = {"in_memory": set(), "saved": set()}
            for r in step:
                if r.get("replaced_by") and r["r"] in by:
                    by[r["r"]].add((r["e"], r["replaced_by"]))
            assert by["in_memory"] <= by["saved"], "a message went before the row of what it replaces"
            replaced += len(by["in_memory"])
        assert replaced

    return [steps], [ONE, TWO], expect


def without_time_of_definitions(lines):
    """A known difference: the health thread stores the definitions that wait before it stores an event. In C they waited for the metadata thread. So the
    table has them with other times and in another order."""
    found = []
    for is_definition, some in itertools.groupby(lines, lambda line: line.startswith("alert_hash {")):
        found += sorted(re.sub(r'"date_updated": \d+, ', "", line) for line in some) if is_definition else some
    return found


CASES = [before_messages, chart_goes, node_goes, archived_while_refused, health_waits, snapshot, told_to_cloud, snapshot_after_disconnect, end_of_agent, late, goes_when_told, ids_from_tables, retention, absent, sent_long_ago, in_use, refused("writes"), refused("growth")]


@pytest.mark.parametrize("case", CASES, ids=lambda case: case.__name__)
def test_log(pytestconfig, tmp_path, case):
    if not pytestconfig.getoption("--agent"):
        pytest.skip("no --agent given")

    def play(program, name, engine):
        root = tmp_path / name
        root.mkdir()
        runs, rules, expect, *conf = case(root)
        # in memory: some cases change the copy of the database that the next run begins with
        found = without_time_of_definitions(left(program, root, engine, runs, rules, KINDS, *conf, begin={}))
        seen = Seen(root, len(runs))
        assert_whole(seen.rows, seen.alerts)
        expect(seen)
        return found

    check_all(pytestconfig, f"log_{case.__name__}", play)


# Notes each event that is stored before its definition: the history does not show it, and the next start does not read it.
WATCH = {"do": "database", "sql": """
    CREATE TABLE early (name);
    CREATE TRIGGER early AFTER INSERT ON health_log WHEN NOT EXISTS (SELECT 1 FROM alert_hash WHERE hash_id = NEW.config_hash_id) BEGIN INSERT INTO early VALUES (NEW.name); END;
    CREATE TRIGGER early_change AFTER UPDATE ON health_log WHEN NOT EXISTS (SELECT 1 FROM alert_hash WHERE hash_id = NEW.config_hash_id) BEGIN INSERT INTO early VALUES (NEW.name); END;"""}


def query(root, sql):
    with sqlite3.connect(f"file:{root / 'state.db'}?mode=ro", uri=True) as db:
        return db.execute(sql).fetchall()


def edit(action, name, info):
    return config(action, name, json.dumps(form(name, info=info)))


def test_definition_first(pytestconfig, tmp_path):
    """An event is never stored before its definition, whoever is the first to store something: at a start, after a change on the configuration page and
    after a reload. What waits when the Agent ends, or the database lost, is stored at the next start, before the log is read."""
    agent = pytestconfig.getoption("--agent")
    if not agent:
        pytest.skip("no --agent given")
    write = {"do": "file", "name": "b.conf", "text": alert("three", "calc: $value", *LEVELS)}
    first = [STEPS, WATCH, chart(), values(PART, a=10), SAVE, values(PART, a=100), edit("add", "new", "1"), values(40, a=10), SAVE, values(PART, a=100), edit("update", "new", "2"), SAVE, values(PART, a=10),
             write, {"do": "reload"}, values(30, a=100), SAVE, values(PART, a=1000), edit("update", "new", "3"), edit("add", "last", "4")]
    left(agent, tmp_path, "rust", [first], [ONE, TWO], KINDS)
    names = "SELECT coalesce(alarm, template), info FROM alert_hash ORDER BY rowid"
    # the reload stores all once more
    assert query(tmp_path, "SELECT * FROM early") == [] and query(tmp_path, names) == [("new", "1"), ("one", None), ("two", None), ("three", None), ("new", "2")]
    before = query(tmp_path, "SELECT name, alarm_id FROM health_log")
    assert {name for name, _ in before} == {"one", "two", "three", "new"}

    with sqlite3.connect(tmp_path / "state.db") as db:
        db.execute("DELETE FROM alert_hash WHERE alarm = 'one' OR template = 'three'")
    db.close()
    second = {"do": "start", "metasync": "steps", "at": START + 100_000, "restart": True}
    trace = outside.play(agent, tmp_path, [second, chart(), values(PART, a=100)], {"a.conf": ONE + TWO, "b.conf": write["text"]})
    assert {r["name"] for r in scenario.records(trace, "loaded")} == {"one", "two", "three", "new"}
    assert query(tmp_path, "SELECT * FROM early") == [] and {("new", "3"), ("last", "4")} < set(query(tmp_path, names))
    assert set(before) < set(query(tmp_path, "SELECT name, alarm_id FROM health_log"))


def test_definition_first_in_a_pass(pytestconfig, tmp_path):
    """The same without a metadata thread, for an alert that somebody adds while a message is sent: the health thread stores its first events."""
    agent = pytestconfig.getoption("--agent")
    if not agent:
        pytest.skip("no --agent given")
    steps = [{"do": "start"}, WATCH, chart(), when_told("one", edit("add", "new", "1")), values(60, a=100), values(PART, a=10)]
    left(agent, tmp_path, "rust", [steps], [ONE], KINDS)
    assert query(tmp_path, "SELECT * FROM early") == []
    assert {name for name, in query(tmp_path, "SELECT name FROM health_log")} == {"one", "new"}


@pytest.mark.parametrize("what", ("the node leaves", "the Agent ends"))
def test_pass_is_cut_short(pytestconfig, tmp_path, what):
    """While the first of twenty reminders is sent, their node disconnects, or the Agent is told to end: the others are not sent any more."""
    if not pytestconfig.getoption("--agent"):
        pytest.skip("no --agent given")
    names = [f"reminded{number:02}" for number in range(20)]
    end = disconnect() if what == "the node leaves" else {"do": "stop"}
    steps = [{"do": "start"}, connect(), chart(node="child"), values(30, child__a=100), when_told(names[0], end), values(60, child__a=100)]
    stream_conf(tmp_path)
    alerts = "".join(alert(name, "calc: $value", *LEVELS, "repeat: warning 60s", on="test.context", kind="template") for name in names)
    trace = outside.play(pytestconfig.getoption("--agent"), tmp_path, steps, {"a.conf": alerts})
    sent = len(list(scenario.records(trace, "message")))
    # the end is told by another thread, so some more may go
    assert sent == 21 if what == "the node leaves" else 21 <= sent < 30, sent


def test_definition_refused(pytestconfig, tmp_path):
    """The database refuses a definition. It gets it with the next one that is new, then a minute later, again and again. The others are stored at once, and events
    do not wait."""
    agent = pytestconfig.getoption("--agent")
    if not agent:
        pytest.skip("no --agent given")

    def note(name):
        return {"do": "database", "sql": f"CREATE TABLE {name} AS SELECT template AS name FROM alert_hash WHERE info IS NOT NULL ORDER BY rowid; CREATE TABLE events_{name} AS SELECT name FROM health_log"}

    def some(times):
        return [step for n in range(times) for step in (values(5, a=(10, 100)[n % 2]), SAVE)]

    refuse_bad = "CREATE TRIGGER no BEFORE INSERT ON alert_hash WHEN NEW.template = 'bad' BEGIN SELECT RAISE(ABORT, 'refused by the test'); END"
    steps = [STEPS, {"do": "database", "sql": refuse_bad}, chart(), *some(4), edit("add", "bad", "1"), edit("add", "good", "2"), *some(4), note("soon"), edit("add", "next", "3"), SAVE, note("new"), {"do": "database", "watch": "INTO alert_hash"}, *some(12), note("later"), *some(24), note("last"),
             {"do": "database", "sql": "DROP TRIGGER no"}, *some(13), note("after"), *some(30)]
    left(agent, tmp_path, "rust", [steps], [ONE, TWO], KINDS)
    assert [query(tmp_path, f"SELECT name FROM {when}") for when in ("soon", "new", "later", "last", "after")] == [[("good",)], [("good",), ("next",)], [("good",), ("next",)], [("good",), ("next",)], [("good",), ("next",), ("bad",)]]
    assert ("bad",) in query(tmp_path, "SELECT name FROM events_soon")
    # each try is one line at most
    lines = [line for line in open(tmp_path / "agent.log", errors="replace") if "SQL: " in line]
    assert lines and all("refused by the test" in line and "INTO alert_hash" in line for line in lines), lines
    # the last one works
    times = [one["now"] for one in scenario.records(tmp_path / "trace.jsonl", "statement")]
    assert len(times) in (3, 4) and all(60 <= later - sooner <= 75 for sooner, later in itertools.pairwise(times)), times


def test_charts_are_stored_again(pytestconfig, tmp_path):
    """A dimension takes back the whole transaction in which the metadata thread stores charts, as a full disk does. The next scan stores all charts of the node
    again, also those that came before it."""
    if not pytestconfig.getoption("--agent"):
        pytest.skip("no --agent given")

    def note(name):
        tables = ("chart", "id"), ("dimension", "id"), ("chart_label", "label_key")
        return {"do": "database", "sql": ";".join(f"CREATE TABLE {name}_{table} AS SELECT {column} AS name FROM {table}" for table, column in tables)}

    def noted(name, table):
        return {one for one, in query(tmp_path, f"SELECT name FROM {name}_{table}")}

    undo = "CREATE TRIGGER no BEFORE INSERT ON dimension WHEN NEW.id = 'bad' BEGIN SELECT RAISE(ROLLBACK, 'undone by the test'); END"
    steps = [STEPS, {"do": "database", "sql": undo}, chart("test.a", dims=("first",), labels={"own": "label"}), chart("test.b", dims=("good", "bad", "last")), chart("test.c", dims=("other",)), SAVE, note("undone"),
             {"do": "database", "sql": "DROP TRIGGER no"}, SAVE, note("again")]
    left(pytestconfig.getoption("--agent"), tmp_path, "rust", [steps], [ONE], KINDS)
    assert (noted("undone", "chart"), noted("undone", "dimension")) == ({"c"}, {"last", "other"}) and "own" not in noted("undone", "chart_label")
    assert (noted("again", "chart"), noted("again", "dimension")) == ({"a", "b", "c"}, {"first", "good", "bad", "last", "other"}) and "own" in noted("again", "chart_label")
    assert "Failed to store its charts, they are stored again" in (tmp_path / "agent.log").read_text(errors="replace")


def test_refused_before_the_archive(pytestconfig, tmp_path):
    """The engine in C lost these rows, so this is not compared."""
    if not pytestconfig.getoption("--agent"):
        pytest.skip("no --agent given")
    runs, rules, expect = refused_and_archived(tmp_path, [SAVE, ARCHIVE])
    left(pytestconfig.getoption("--agent"), tmp_path, "rust", runs, rules, KINDS)
    expect(Seen(tmp_path, len(runs)))


def test_health_log(pytestconfig, tmp_path):
    """The lines about transitions in the log of the Agent."""
    if not pytestconfig.getoption("--agent"):
        pytest.skip("no --agent given")

    def play(program, name, engine):
        root = tmp_path / name
        texts = "class: Latency", "type: System", "component: Disk", "summary: S of $chart", "info: I of $chart", "to: people", "delay: down 5s", "repeat: warning 5s critical 7s"
        rules = {"a.conf": alert("full", "calc: $value", *LEVELS, *texts) + "\n" + alert("bare", "calc: $value", *LEVELS, "to:", "exec: other") + "\n" +
                 alert("gaps", "calc: $value", "every: 1s", "warn: ($this > 50) ? (nan) : ($this > 5)", "units: MiB/s", 'info: 100% "é"') + "\n" +
                 alert("never", "calc: $value", "every: 1s", "warn: nan")}
        steps = [chart(name="test.pretty"), *(values(12, a=n) for n in (10, 100, 1000, 100, 1000, 10, 1000, 100)), values(12), values(90, a=1000), {"do": "obsolete", "chart": "test.a"}, values(12)]
        outside.play(program, root, [{"do": "start"}, *steps], rules, engine=engine)
        lines = list(outside.health_log(root))
        assert {re.search(r"alert_status=(\w+)", line)[1] for line in lines} >= {"REMOVED", "UNDEFINED", "UNINITIALIZED", "CLEAR", "WARNING", "CRITICAL"}
        return lines

    check_all(pytestconfig, "health_log", play)


RULES_TOLD = """
groups:
  - name: g
    interval: 1s
    rules:
      - alert: full
        expr: max by (netdata_host_id, netdata_host_name, instance) (test_context{netdata_dimension_name="value"})
        warning: {above: 5}
        critical: {above: 50}
        no_data: {critical: 1m}
        unit: "MiB/s"
        notify: people
        labels: {class: Latency, component: Disk, type: System}
        annotations: {summary: 'S "of" it, é', description: "I of {{ $value }}"}
      - {alert: bare, expr: 'test_context{netdata_dimension_name="value"} > 50'}
      - {alert: every_node, expr: 'sum(test_context{netdata_dimension_name="value"})', warning: {above: 100}}
  - name: small
    interval: 1s
    limit: 1
    rules: [{alert: few, expr: 'test_context{netdata_dimension_name="value"} > 5'}]
"""


@pytest.mark.rules
def test_log_of_rules(pytestconfig, tmp_path):
    """The same for the alerts of alerts.d, with each reason why a level changes, and with a node that nobody knows any more."""
    if not pytestconfig.getoption("--agent"):
        pytest.skip("no --agent given")

    def play(program, name, engine):
        root = tmp_path / name
        root.mkdir()
        stream_conf(root)
        changed = {"do": "file", "in": "alerts.d", "name": "a.yaml", "text": RULES_TOLD.replace("sum(", "max(")}
        steps = [chart(name="test.pretty"), connect(), chart(node="child"), *(values(5, a=n, child__a=10) for n in (10, 100, 1000, 100, 1000, 10, 100)),
                 values(5, a=1000, child__a=100), values(5, a=10, child__a=1000), changed, {"do": "reload"}, values(5, a=10, child__a=1000), disconnect(), {"do": "remove_node", "node": "child"},
                 values(400, a=100), values(400), {"do": "obsolete", "chart": "test.a"}, values(400)]
        outside.play(program, root, [{"do": "start"}, *steps], {}, engine=engine, rules={"a.yaml": RULES_TOLD})
        # these numbers are random
        ids = {}
        lines = [re.sub(r"(?<= alert_id=)\d+", lambda m: ids.setdefault(m[0], f"alert{len(ids)}"), line) for line in outside.health_log(root)]
        text = "".join(lines)
        assert set(re.findall(r" level=(\w+)", text)) == {"critical", "warning", "info", "notice"}
        assert all(f", because {why}." in text for why in ("its data is missing", "its rule was changed", "its rule has more alerts than its limit", "what it watched is gone"))
        assert "on node '00000000-" in text, "the node is known"
        return lines

    check_all(pytestconfig, "health_log_of_rules", play)


ON_NO_CHART = """
    -- old Agents made it with names that can be NULL
    ALTER TABLE host RENAME TO newer; CREATE TABLE host AS SELECT * FROM newer; DROP TABLE newer;
    INSERT INTO host (host_id, hostname) VALUES (x'01', 'short'), ('text', 'text'), (x'{two}', 'second'), (x'{three}', 'forgotten, since it has no chart'), (x'{four}', x'6f6464ff'), (x'{six}', NULL);
    INSERT INTO chart (chart_id, host_id, type, id) VALUES (x'a1', x'{one}', 'test', 'a'), (x'a2', x'{two}', 'test', 'a'), (x'a3', x'{two}', 'test', 'both'), (x'a4', x'{four}', 'test', NULL),
        (x'a5', x'01', 'test', 'a'), (x'a6', 'text', 'test', 'a'), (x'a7', x'{six}', 'test', 'a');
    INSERT INTO health_log (host_id, alarm_id, name, chart, kind) VALUES
        (x'{one}', 1, 'stays', 'test.a', NULL), (x'{one}', 2, 'goes', 'test.b', NULL), (x'{one}', 3, 'of kind {kind}', 'test.b', {kind}),
        (x'{one}', 5, 'goes, its chart is of the second node', 'test.both', NULL), (x'{one}', 6, 'stays without a chart', NULL, NULL), (x'{one}', 7, 'goes, the case is another', 'test.A', NULL),
        (x'{two}', 1, 'stays', 'test.both', NULL), (x'{two}', 2, 'goes', 'test.b', NULL), (x'{three}', 1, 'goes', 'test.a', NULL), (x'{three}', 2, 'of kind {kind}', 'test.a', {kind}),
        (x'{four}', 1, 'stays, since one chart has no name', 'test.b', NULL), (x'{five}', 1, 'stays, its node is not known', 'test.b', NULL), (x'01', 1, 'stays, no id of a node', 'test.b', NULL);
"""


@pytest.mark.parametrize("kind", [2, pytest.param(1, marks=pytest.mark.rules)])
def test_cleanup(pytestconfig, tmp_path, kind):
    """`-W sqlite-alert-cleanup` deletes the alerts of charts that the database does not have. Those of alerts.d, of kind 1, are not its business: they can have no chart."""
    if not pytestconfig.getoption("--agent"):
        pytest.skip("no --agent given")

    def play(program, name, engine):
        root = tmp_path / name
        root.mkdir()
        left(program, root, engine, [[{"do": "start", "file": 1}, chart(), values(PART, a=10)]], [ONE])
        with sqlite3.connect(root / "cache/netdata-meta.db") as db:
            one, = db.execute("SELECT DISTINCT host_id FROM health_log").fetchone()
            db.execute("DELETE FROM health_log")
            db.executescript(ON_NO_CHART.format(kind=kind, one=one.hex(), **{name: f"{at:032x}" for at, name in enumerate(("two", "three", "four", "five", "six"), 2)}))
        db.close()
        command = [Path(program).resolve(), "-c", root / "etc/netdata.conf", "-W", "sqlite-alert-cleanup"]
        done = subprocess.run(command, capture_output=True, cwd=root, env={"NETDATA_RUN_DIR": str(root / "run"), "TZ": "UTC"}, check=True)
        text = (done.stdout + done.stderr).decode("utf-8", "surrogateescape").replace(one.hex(), "ONE").replace(str(uuid.UUID(bytes=one)), "ONE")
        lines = [re.sub(r"^.* level=(\w+) .*?(?= msg=)", r"\1", line) for line in text.splitlines(keepends=True) if "database" not in line and "SQLITE: heap" not in line]
        with sqlite3.connect(root / "cache/netdata-meta.db") as db:
            lines += [f"{'ONE' if host == one else host.hex()} {name}\n" for host, name in db.execute("SELECT host_id, name FROM health_log ORDER BY rowid")]
        db.close()
        assert any("Alert cleanup done" in line for line in lines), text
        return lines

    check_all(pytestconfig, f"cleanup_{kind}", play)


def test_node_removed(pytestconfig, tmp_path):
    """A child is removed for good while its rows wait. They are written all the same, and as rows of this child."""
    agent = pytestconfig.getoption("--agent")
    if not agent:
        pytest.skip("no --agent given")
    stream_conf(tmp_path)
    steps = [STEPS, chart(), connect(), chart(node="child"), values(PART, a=10, child__a=10), SAVE, values(PART, a=10, child__a=100), disconnect(), {"do": "remove_node", "node": "child"},
             values(PART, a=10), SAVE]
    left(agent, tmp_path, "rust", [steps], [ONE, TWO])
    rows, _ = read_log(tmp_path / "state.db")
    child = next(r["host_id"] for r in rows if r["alarm_id"] >= 1_001_000_000)
    assert [(r["name"], r["host_id"]) for r in rows if r["new_status"] == -2 and r["when_key"] == START + 24] == [("one", child), ("two", child)]


# Notes what it is told. One line, so that many can write at once.
NOTES = """#!/bin/sh
echo "${29} $9 $7" >> told
"""


@pytest.mark.parametrize("part", range(4))
def test_crash(pytestconfig, tmp_path, part):
    """The Agent is killed at a random moment, and starts again: the tables have each transition that people were told of, and each reminder."""
    agent = pytestconfig.getoption("--agent")
    if not agent:
        pytest.skip("no --agent given")
    charts = [f"c{n}" for n in range(12)]
    rules = {"a.conf": alert("two", "calc: $value", *LEVELS, on="test.context", kind="template") + alert("reminded", "calc: $value", *LEVELS, "repeat: warning 2s", on="test.context", kind="template")}
    begin = [*(chart(f"test.{id}") for id in charts), values(PART, **{id: 10 for id in charts}), SAVE, values(PART)]
    phases = [step for n in range(24) for step in (values(3, **{id: (100, 1000, 10)[(n + at) % 3] for at, id in enumerate(charts)}), SAVE)]
    count, killed = 0, 0
    for number in range(8):
        draw = random.Random(f"crash {pytestconfig.getoption('--seed')} {part} {number}")
        root = tmp_path / str(number)
        root.mkdir()
        told = root / "told"
        told.touch()
        if number % 2:
            messages = draw.randrange(1, 400)
            killed_when = lambda: told.read_bytes().count(b"\n") >= messages
        else:
            end = time.monotonic() + draw.uniform(0.1, 1.5)
            killed_when = lambda: time.monotonic() > end
        start = {"do": "start", "at": START, "metasync": "steps", "file": 1}
        outside.play(agent, root, [start, *begin, *phases], rules, script=NOTES, killed_when=killed_when)
        before = [line.split() for line in told.read_text().splitlines()]
        # the tables of a run that came to its end
        killed += not (root / "state.db").exists()
        outside.play(agent, root, [{**start, "at": START + 100_000, "restart": True}, *begin], rules, script=NOTES)
        rows, alerts = read_log(root / "state.db")
        assert_whole(rows, alerts)
        there = {str(uuid.UUID(bytes=r["transition_id"])): STATUS[r["new_status"]] for r in rows}
        lost = [one for one in before if there.get(one[0]) != one[1]]
        assert not lost, f"{number}: of {len(before)} that were told, these are not in the tables: {lost}"
        count += len(before)
    assert count and killed, "nobody was told of anything, or no run was killed early"


def without_expressions(lines):
    """A known difference that has nothing to do with the log of alerts: only this Agent says that an expression is broken after `$greenish` was replaced as `$green`."""
    return [line for line in lines if not (line.startswith('log error "failed to parse expression') and "ish" in line)]


def with_metasync(draw, steps, is_later):
    """The same steps with the metadata thread, a child that comes and goes, refused writes, and other work that makes health wait."""
    child = [connect(), chart(node="child"), chart("test.b", "test.d0", node="child")]
    found, is_there, is_refused, is_busy = [{**steps[0], "metasync": "steps", **({"save": True} if not is_later else {})}], False, False, False
    obsolete = set()
    for step in steps[1:]:
        # the metadata thread frees an obsolete chart after a while: nothing touches it until it is made again
        if step["do"] == "run" and "set" in step:
            step = {**step, "set": {id: value for id, value in step["set"].items() if id not in obsolete}}
        elif step["do"] == "chart":
            obsolete.discard(step["id"])
        elif step.get("chart") in obsolete:
            continue
        elif step["do"] == "obsolete":
            obsolete.add(step["chart"])
        if step["do"] == "chart":
            # a message may be late, so a chart that was to go with one may be there again: it stays
            found.append({"do": "free_when_told", "alert": "none", "chart": step["id"]})
        found.append(step)
        if step["do"] != "run":
            continue
        # not at each step: what waits then holds the node back
        if draw.random() < 0.6:
            found.append(SAVE)
        kind = draw.random()
        if kind < 0.15:
            found += [disconnect()] if is_there else child
            is_there = not is_there
        elif kind < 0.2:
            is_refused = not is_refused
            found.append(refuse("writes" if is_refused else "nothing"))
        elif kind < 0.25:
            is_busy = not is_busy
            found.append({"do": "busy", "on": is_busy})
        elif kind < 0.35:
            found.append(LOG)
        elif is_there and kind < 0.6:
            found.append(values(draw.choice([1, 5, 12]), child__a=draw.choice([10, 100, 1000]), child__b=draw.choice([10, 100, 1000])))
    return found


def share_definitions(*roots):
    """A known difference: the engine in C loses a definition that the database refuses, and one that waits when the Agent ends. This one has stored it
    with an event, or tries again. What both have is the same. The next start reads the same log if both have all. One that neither has, as the database
    refused it to the end, this engine stores again before it reads the log, and the one in C after it: both get a row in its place."""
    databases = [sqlite3.connect(root / "state.db") for root in roots]
    columns = ", ".join(name for _, name, *_ in databases[0].execute("PRAGMA table_info(alert_hash)") if name != "date_updated")
    found = [{row[0]: tuple(value.replace(str(root), "ROOT") if isinstance(value, str) else value for value in row) for row in db.execute(f"SELECT {columns} FROM alert_hash")}
             for db, root in zip(databases, roots)]
    for hash in found[0].keys() & found[1].keys():
        assert found[0][hash] == found[1][hash]
    for db, root, has, other in zip(databases, roots, found, reversed(found)):
        rows = [[value.replace("ROOT", str(root)) if isinstance(value, str) else value for value in row] for hash, row in other.items() if hash not in has]
        db.executemany(f"INSERT INTO alert_hash (date_updated, {columns}) VALUES (0, {', '.join('?' * (columns.count(',') + 1))})", rows)
        db.execute("INSERT INTO alert_hash (hash_id, alarm, date_updated) SELECT DISTINCT config_hash_id, name, 0 FROM health_log WHERE config_hash_id NOT IN (SELECT hash_id FROM alert_hash)")
        db.commit()
        db.close()


@pytest.mark.reference
@pytest.mark.parametrize("part", range(4))
def test_random_log(pytestconfig, agents, tmp_path, part):
    """Random runs, where the metadata thread saves now and then, leave the same on both Agents: the log in memory at some moments, and all of test_outside.py."""
    rows = 0
    for number in range(part, pytestconfig.getoption("--count") // 100, 4):
        draw = random.Random(f"log {pytestconfig.getoption('--seed')} {number}")
        runs, alerts, conf = random_engine.scenario(draw)
        root = tmp_path / str(number)
        retention = f"    health log retention = {draw.choice(['1d', '3d'])}\n"
        for name in "refc", "rust":
            (root / name).mkdir(parents=True)
            stream_conf(root / name, retention)
        runs = [with_metasync(draw, steps, at > 0) for at, steps in enumerate(one_after_another(runs))]
        for at, steps in enumerate(runs):
            c, rust = (outside.play(program, root / name, steps, alerts, conf, engine) for program, name, engine in ((agents[1], "refc", "c"), (agents[0], "rust", "rust")))
            share_definitions(root / "refc", root / "rust")
            difference = outside.first_difference(*(without_time_of_definitions(without_expressions(outside.everything(trace, root / name, KINDS))) for trace, name in ((c, "refc"), (rust, "rust"))))
            assert not difference, f"{number}, run {at}: {difference}"
            difference = outside.first_difference(*(outside.health_log(root / name) for name in ("refc", "rust")))
            assert not difference, f"{number}, run {at}, the log of the Agent: {difference}"
            rows += sum(r["r"] == "saved" for r in scenario.records(c, "saved"))
    assert rows, "nothing was saved"
