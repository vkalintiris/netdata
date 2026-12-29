# SPDX-License-Identifier: GPL-3.0-or-later
"""What goes wrong or seldom happens between the Agent and Netdata Cloud: messages that cannot be read, that are refused, or that are too many, a crash
between a message and its mark, a node that is archived, odd values in the tables, and threads.

Each case is compared with the --reference, byte for byte, and with what is stored in outside/cloud_NAME.txt. What it shows is asserted too, with `cloud.py`.
"""

import collections
import hashlib
import json
import random
import re

import pytest

import outside
import random_engine
import scenario
from cloud import Cloud, decode
from test_behaviors import START, alert
from test_log import ONE, PART, SAVE, STEPS, TWO, connect, disconnect, pause, refuse, stream_conf, without_time_of_definitions
from test_outside import KNOWN, LEVELS, chart, check_all, form, config, left, values
from test_reference_readers import agents, cloud as requests, one_after_another  # noqa: F401  agents is a fixture

CHILD = "ff000000-0000-4000-8000-000000000001"
FIRST_NODE, CLAIM = "ff000000-0000-4000-8000-000000000000", "00000000-0000-4000-9000-000000000000"
KINDS = "cloud", "cloud_refused", "cloud_version", "cloud_state", "entry", "notify"
# longer than the end of an alert waits
LONG = 700
# The first pass is 10 seconds after the start. The values are 1, 10 and 100: well, a warning, critical.
WELL, WARNING, CRITICAL = 10, 100, 1000
LAST = "(SELECT max(d.unique_id) FROM health_log_detail d JOIN health_log l USING (health_log_id) WHERE l.name = '{}')"


def do(what, **more):
    return {"do": "cloud", "what": what, **more}


def sql(text):
    return {"do": "database", "sql": text}


def message(name, *fields):
    """fields: (number, text or number)."""
    return raw_message(name, outside.encode([[number, 2 if isinstance(value, str) else 0, value] for number, value in fields]))


def raw_message(name, data):
    return do("message", name=name, hex=data.hex())


VERSION, STATE = do("version"), do("state")


def back(seen, *names):
    """The Agent comes back to a Cloud that has what `seen` has, and says its sums."""
    def steps(root):
        ids = {name: id for id, name in seen.nodes.items()}
        return [do("know"), do("online"), do("stream", versions=[seen.version(ids[name]) for name in ("unittest", *names)])]
    return steps


def at(seen, *names):
    """(time since the start, status) of each entry that came alone, of the alerts with these names or of all."""
    return [(entry["sent"] - START, entry["status"]) for entry in seen.entries if not names or entry["name"] in names]


class Seen(Cloud):
    def __init__(self):
        super().__init__()
        self.sizes = []         # (its number, how many there are, its alerts) of each message of a snapshot of the first node
        self.states_said = []

    def play(self, trace):
        super().play(trace)
        self.states_said += [outside.alert_states(record["answer"]) for record in scenario.records(trace, "cloud_state")]
        return self

    def AlarmSnapshot(self, part, now):
        assert part["chunk_size"] in (0, len(part["alarms"])) and 1 <= part["chunk"] <= part["chunks"]
        if self.nodes[part["node_id"]] == "unittest":
            self.sizes.append((part["chunk"], part["chunks"], len(part["alarms"])))
        super().AlarmSnapshot(part, now)


def nobody_is_told_twice(seen):
    """Each start has one end."""
    levels = {}
    for _, key, before, status, _ in seen.told:
        assert levels.get(key, "CLEAR") == before != status, key
        levels[key] = status


# --- the bytes ---

def test_bytes():
    """The fields that are compared say each byte: another order, a default that is written, a longer number, a part that is no message."""
    whole = [[1, 2, "id"], [8, 0, 1 << 63], [17, 0, 6], [25, 1, "\0" * 7 + "@"], [7, 2, [[3, 2, "chart"], [10, 0, (1 << 64) - 3600]]], [7, 2, ""]]
    data = outside.encode(whole)
    assert outside.message(data) == whole
    assert outside.message(data + b"\x78\x00") != whole and outside.message(outside.encode(whole[::-1])) != whole
    for overlong in (b"\x08\x81\x00", b"\x88\x00\x01"):
        with pytest.raises(AssertionError):
            outside.message(overlong)
    inner = b"\x0a\x03\x08\x81\x00"
    assert outside.message(inner) == [[1, 2, "\x08\x81\x00"]], "a part that would be written another way is a text"


# --- the messages of Cloud ---

def requests_of_cloud(root, seen):
    """Each message of Cloud, whole and damaged, with other ids and sums. What cannot be read or is for others changes nothing."""
    # `bare` has no levels, so Cloud never hears of it
    rules = [ONE, TWO, alert("bare", "calc: $value", "every: 1s", on="test.context", kind="template")]
    stream, check, every = "StartAlarmStreaming", "SendAlarmCheckpoint", "SendAlarmSnapshot"
    none = "00000000-0000-4000-9000-00000000000f"
    whole = outside.encode([[1, 2, FIRST_NODE], [2, 2, CLAIM], [3, 0, 5]])
    refused = [message(stream), message(stream, (1, "")), message(stream, (1, none), (5, 5)), message(stream, (1, "no id"), (5, 5)),
               message(stream, (1, FIRST_NODE[:-1]), (5, 5)), message(stream, (1, "x" + FIRST_NODE), (5, 5)), message(check, (1, none), (2, CLAIM), (3, 5)),
               raw_message(check, whole[:-1]), raw_message(check, whole[:20]), raw_message(check, whole + b"\x0f"), raw_message(check, whole + b"\x00"), raw_message(check, whole + b"\x0a\x02\xff\xfe"),
               raw_message(check, b"\x08\x01" + whole + b"\x80" * 11), raw_message(check, whole + b"\x1a"),
               message(check, (1, FIRST_NODE), (2, none), (3, 5)), message(check, (1, FIRST_NODE), (3, 5)), message(check, (1, FIRST_NODE), (2, CLAIM), (3, 1)),
               message(every, (1, FIRST_NODE), (2, none), (5, none)), message(every, (1, none), (2, CLAIM), (5, none)), message("NoSuchMessage", (1, FIRST_NODE)), message("", (1, FIRST_NODE)),
               message("SendAlarmConfiguration", (1, none)), message("SendAlarmConfiguration", (1, "no id")), message("SendAlarmConfiguration"), raw_message("SendAlarmConfiguration", b"\x0a\xff")]
    taken = [message(check, (1, FIRST_NODE), (2, CLAIM)), message(check, (1, FIRST_NODE), (2, CLAIM), (3, (1 << 64) - 1)), message(every, (1, FIRST_NODE), (2, CLAIM)),
             # unknown fields, the last of several, another order, a number that is longer than it must be
             raw_message(check, whole + outside.encode([[9, 0, 7], [15, 2, "more"], [14, 5, "1234"], [13, 1, "12345678"]])), message(check, (1, none), (2, none), (3, 1), (1, FIRST_NODE), (2, CLAIM), (3, 5)),
             message(check, (3, 5), (2, CLAIM), (1, FIRST_NODE)), raw_message(check, outside.encode([[1, 2, FIRST_NODE], [2, 2, CLAIM]]) + b"\x18\x85\x80\x00"),
             message(stream, (1, FIRST_NODE), (2, 3), (3, 4), (4, 1), (5, 7)),
             # what follows an id does not count
             message(stream, (1, FIRST_NODE + "\0more"), (5, 5)), message(stream, (1, FIRST_NODE + "0"), (5, 5))]
    # an id in another form is the same one
    of_child = [message(stream, (1, id), (5, 5)) for id in (CHILD.upper(), CHILD.replace("-", ""))]
    steps = [chart(), {"do": "node", "node": "child", "labels": {}}, chart("test.b", node="child"), do("know"), do("online"), *refused, values(25, a=WELL, child__b=WELL), do("stream"),
             values(20, a=CRITICAL, child__b=WELL), STATE]
    for step in refused:
        steps += [step, values(2, a=CRITICAL, child__b=WELL)]
    steps.append(STATE)
    for step in taken + of_child:
        steps += [step, values(3, a=CRITICAL, child__b=WELL)]
    steps += [STATE, do("configs"), message("SendAlarmConfiguration", (1, "0" * 31)), VERSION]

    def expect():
        assert [[node[1]["alert-snapshot-count"] for node in nodes] for nodes in seen.states_said] == [[0, 0], [0, 0], [len(taken), len(of_child)]], seen.states_said
        assert len(seen.sizes) == len(taken) and len(seen.configs) == 3
        assert seen.steps_told() == [("one", "test.a", "CLEAR", "CRITICAL"), ("two", "test.a", "CLEAR", "CRITICAL")]

    return [steps], rules, expect


def before_the_stream(root, seen):
    """What happened before Cloud asks for the alerts comes with the snapshot. A sum of 1 wants none, and two requests at once get one.
    Without a claim nothing is sent."""
    steps = [chart(), do("online"), values(20, a=CRITICAL), do("know"), values(20, a=WELL), do("stream", versions=[1]), values(20, a=CRITICAL), do("snapshot"), do("snapshot"), values(3, a=CRITICAL), VERSION]

    def expect():
        assert seen.sizes == [(1, 1, 2)] and {status for *_, status in seen.states()} == {"CRITICAL"}

    return [steps], [ONE, TWO], expect


def health_is_off(root, seen):
    """A child without health has no alerts to ask for."""
    stream_conf(root, "    health enabled = no\n")
    child = chart("test.b", node="child")
    steps = [chart(), connect(), child, *KNOWN, values(20, a=CRITICAL, child__b=CRITICAL), STATE, do("stream", versions=[5, 5]), values(3, a=CRITICAL, child__b=CRITICAL), do("snapshot"),
             values(3, a=CRITICAL, child__b=CRITICAL), STATE, VERSION]

    def expect():
        assert [[node[1]["updates"] for node in nodes] for nodes in seen.states_said] == [[1, 0]] * 2 and {node for node, *_ in seen.states()} == {"unittest"}

    return [steps], [ONE, TWO], expect


def edited_definitions(root, seen):
    """An edit makes a new definition, and Cloud is sent it at once, unless it has this one already."""
    text = json.dumps
    steps = [chart(), chart("test.b", "test.other"), *KNOWN, values(30, a=WARNING, b=WARNING), config("add", "new", text(form("new"))), values(5, a=100, b=100), config("disable", "new"), config("enable", "new"),
             config("update", "new", text(form("new", info="I"))), config("update", "new", text(form("new"))), values(5, a=100, b=100), config("add", "unseen", text(form("unseen", on="test.none"))),
             config("update", "unseen", text(form("unseen", on="test.none", info="I"))), do("offline"), config("update", "new", text(form("new", info="II"))), do("online"), values(5, a=100, b=100),
             do("refuse", times=1), config("update", "new", text(form("new", info="I"))), values(5, a=100, b=100), do("configs"), VERSION]

    def expect():
        assert any(one["template"] == "new" and one["info"] == "I" for one in seen.configs.values())

    return [steps], [ONE], expect


# --- messages that do not arrive ---

FIVE = [alert(f"a{n}", "calc: $value", *LEVELS) for n in range(5)]


def refused_events(root, seen):
    """An event that is refused waits with those after it, and the sum of the Agent does not have it. Each comes once, in their order."""
    steps = [chart(), *KNOWN, values(30, a=WELL), VERSION, do("refuse", after=2, times=3), values(2, a=CRITICAL), VERSION, values(1, a=CRITICAL), VERSION, values(5, a=CRITICAL), VERSION,
             # they end while they wait
             do("refuse", times=30), values(12, a=WARNING), VERSION, values(25, a=WELL), VERSION, STATE]

    def expect():
        raised = [one for one in at(seen) if one[1] == "CRITICAL"]
        assert [when - raised[0][0] for when, _ in raised] == [0, 0, 3, 3, 3], at(seen)
        assert [status for _, status in at(seen)] == ["CLEAR"] * 5 + ["CRITICAL"] * 5 + ["CLEAR"] * 5, at(seen)
        nobody_is_told_twice(seen)

    return [steps], FIVE, expect


def too_big(root, seen):
    """An event that can never be sent does not hold up the others. The next snapshot has it."""
    steps = [chart(), *KNOWN, values(30, a=WELL), do("refuse", after=1, times=2, too_big=1), values(5, a=CRITICAL), STATE, do("snapshot"), values(5, a=CRITICAL), VERSION]

    def expect():
        assert [name for name, *_ in seen.steps_told()] == ["a0", "a3", "a4", "a1", "a2"] and len(seen.entries) == 8, seen.steps_told()

    return [steps], FIVE, expect


def offline_in_the_middle(root, seen):
    """The connection breaks after some events of a batch. The rest comes when it is there again, without what came and went meanwhile."""
    steps = [chart(), chart("test.b"), *KNOWN, values(30, a=WELL, b=WELL), do("offline", after=2), values(5, a=CRITICAL, b=WELL), VERSION, STATE, values(20, a=CRITICAL, b=CRITICAL),
             values(20, a=CRITICAL, b=WELL), VERSION, do("online"), values(20, a=CRITICAL, b=WELL), VERSION, STATE]

    def expect():
        told = [(when - START, name, chart, status) for when, (_, name, chart), _, status, _ in seen.told]
        assert [name for when, name, *_ in told if when < 40] == ["a0", "a1"] and [name for when, name, *_ in told if when > 74] == ["a2", "a3", "a4", "two"], told
        assert {(chart, status) for *_, chart, status in told} == {("test.a", "CRITICAL")}
        nobody_is_told_twice(seen)

    return [steps], [*FIVE, TWO], expect


def refused_snapshots(root, seen):
    """A snapshot that breaks off changes nothing in Cloud, and the whole of it comes again, without another request. A part that can never be sent does not come again."""
    many = [chart(f"test.c{n}") for n in range(41)]
    rules = [alert(f"t{n}", "calc: $value", *LEVELS, on="test.context", kind="template") for n in range(50)]
    run = {"do": "run", "n": 5, "set": {f"test.c{n}": {"value": WARNING} for n in range(41)}}
    steps = [*many, do("know"), do("online"), {**run, "n": 25}, do("stream", versions=[1]), run]
    later = {**run, "n": 25}
    for broken in (do("refuse", times=1), do("refuse", times=9), do("refuse", after=1), do("offline", after=1)):
        steps += [broken, do("snapshot"), run, do("online"), do("refuse", times=0), later, VERSION, STATE]
    steps += [do("refuse", times=1, too_big=1), do("snapshot"), later, STATE, do("snapshot"), later, VERSION, STATE]

    def expect():
        assert len(seen.alerts) == 2050 and seen.snapshots == 5, seen.sizes

    return [steps], rules, expect


def unread_snapshot(root, seen):
    """The alerts cannot be read for the snapshot. It is not taken for a node without alerts, and comes when they can be read."""
    steps = [chart(), *KNOWN, values(30, a=CRITICAL), sql("ALTER TABLE alert_hash RENAME TO away"), do("snapshot"), values(30, a=CRITICAL), STATE, sql("ALTER TABLE away RENAME TO alert_hash"), values(20, a=CRITICAL), VERSION, STATE]

    def expect():
        assert [node[1]["alert-snapshot-count"] for node, in seen.states_said] == [0, 1] and seen.snapshots == 1
        assert seen.states() == [("unittest", "one", "test.a", "CRITICAL")], seen.states()

    return [steps], [ONE], expect


# --- the edges of a batch and of a part ---

def waiting(count):
    """So many events wait for Cloud: it takes 50 of a node in a second."""
    def case(root, seen):
        rules = [alert(f"n{n}", "calc: $value", *LEVELS) for n in range(count)]
        steps = [chart(), {"do": "node", "node": "child", "labels": {}}, chart("test.b", node="child"), *KNOWN, do("offline"), values(15, a=WARNING, child__b=WARNING), do("online"),
                 values(count // 50 + 3, a=WARNING, child__b=WARNING), VERSION, STATE]

        def expect():
            times = collections.Counter(entry["sent"] for entry in seen.entries if entry["chart"] == "test.a")
            assert [n for _, n in sorted(times.items())] == [50] * (count // 50) + [count % 50] * (count % 50 > 0)
            assert max(times) - min(times) == len(times) - 1 and len(seen.told) == count + 1

        return [steps], [*rules, alert("other", "calc: $value", *LEVELS, on="test.b")], expect

    case.__name__ = f"waiting_{count}"
    return case


def not_asked_for(count):
    """Cloud did not ask for the alerts: they count as sent, 500 in a second, and come when it asks."""
    def case(root, seen):
        rules = [alert(f"n{n}", "calc: $value", *LEVELS) for n in range(count)]
        steps = [chart(), do("know"), values(15, a=WARNING), do("online"), *[values(1, a=WARNING), STATE] * 3, do("stream", versions=[1]), values(3, a=WARNING), STATE,
                 do("snapshot"), values(3, a=WARNING), VERSION]

        def expect():
            assert seen.sizes == [(1, 1, count)] and not seen.entries

        return [steps], rules, expect

    case.__name__ = f"not_asked_for_{count}"
    return case


def snapshot_of(count):
    """A message of a snapshot has 1000 alerts at most, and the last one the rest."""
    def case(root, seen):
        templates, single = divmod(count, 50)
        rules = [alert(f"t{n}", "calc: $value", *LEVELS, on="test.context", kind="template") for n in range(templates)]
        rules += [alert("single", "calc: $value", *LEVELS, on=f"test.c{n}") for n in range(single)]
        run = {"do": "run", "n": 5, "set": {**{f"test.c{n}": {"value": WARNING if n % 3 else WELL} for n in range(50)}, "child:test.b": {"value": WARNING}}}
        steps = [*(chart(f"test.c{n}") for n in range(50)), {"do": "node", "node": "child", "labels": {}}, chart("test.b", "test.other", node="child"), do("know"), do("online"), {**run, "n": 25}, do("stream", versions=[2, 2]),
                 run, VERSION, STATE]

        def expect():
            assert seen.sizes == [(n + 1, -(-count // 1000), min(1000, count - 1000 * n)) for n in range(-(-count // 1000))]
            assert len([one for one in seen.alerts if one[2] != "test.b"]) == count

        return [steps], [*rules, alert("other", "calc: $value", *LEVELS, on="test.b")], expect

    case.__name__ = f"snapshot_of_{count}"
    return case


def no_alerts(root, seen):
    """Cloud still has alerts of a node that has none now. It gets a snapshot without alerts, and drops them."""
    steps = [chart(), do("know"), do("online"), do("stream", versions=[2]), values(15, a=WELL), STATE, do("check", versions=[7]), values(15, a=WELL), STATE]

    def expect():
        assert seen.snapshots == 2 and not seen.alerts

    return [steps], [], expect


# --- what waits for what ---

def queue(root, seen):
    """An event waits by its status: a level is told at once, the end of it after ten seconds, the end of a well alert after ten minutes. A newer one takes the place
    of one that waits, and Cloud hears nothing when it knows the status."""
    gone = {"do": "obsolete", "chart": "test.a"}
    steps = [chart(), *KNOWN, values(30, a=WELL), values(5, a=CRITICAL), values(5, a=WELL), values(20, a=WARNING), values(20, a=WELL), VERSION, do("offline"), values(20, a=WARNING), values(20, a=WELL),
             do("online"), values(20, a=WELL), VERSION, values(5, a=CRITICAL), gone, values(400), VERSION, chart(), values(30, a=WELL), gone, values(LONG), VERSION, values(LONG), VERSION, STATE]

    def expect():
        entries = [(entry["status"], entry["when"] - START, entry["sent"] - START) for entry in seen.entries]
        assert [status for status, *_ in entries] == ["CLEAR", "CRITICAL", "WARNING", "CLEAR", "CLEAR", "CRITICAL", "REMOVED", "CLEAR", "REMOVED"], entries
        assert [sent - when - 1 for _, when, sent in entries][:4] == [10, 0, 0, 10] and entries[5][2] == entries[5][1] + 1
        assert entries[6][2] - entries[6][1] < 60 < 600 < entries[8][2] - entries[8][1], entries
        assert not seen.states()

    return [steps], [ONE], expect


def newer_event(root, seen):
    """A newer event takes the row of one that is just sent, or just moved on: it stays in its queue, though the older one is taken from there. Triggers do here
    what another thread does."""
    newer = "(SELECT max(unique_id) FROM health_log_detail WHERE health_log_id = NEW.health_log_id)"
    warning = "(SELECT max(d.unique_id) FROM health_log_detail d JOIN health_log l USING (health_log_id) WHERE l.name = 'one' AND d.new_status = 3)"
    queued = "health_log_id = (SELECT health_log_id FROM health_log WHERE name = 'one')"
    sent = "AFTER {} ON alert_version WHEN NEW.unique_id < " + newer + " BEGIN UPDATE aclk_queue SET unique_id = " + newer + " WHERE health_log_id = NEW.health_log_id; END"
    moved = "AFTER {} ON aclk_queue WHEN NEW.unique_id < " + newer + " BEGIN UPDATE alert_queue SET unique_id = " + newer + ", status = 4 WHERE health_log_id = NEW.health_log_id; END"
    events = "INSERT", "UPDATE"
    steps = [chart(), chart("test.b"), *KNOWN, values(30, a=WELL, b=WELL), do("offline"), values(5, a=WARNING, b=WELL), values(5, a=CRITICAL, b=WELL), sql(f"UPDATE aclk_queue SET unique_id = {warning} WHERE {queued}"),
             *(sql(f"CREATE TRIGGER sent_{what} {sent.format(what)}") for what in events), do("online"), values(5, a=CRITICAL, b=WELL), VERSION, *(sql(f"DROP TRIGGER sent_{what}") for what in events),
             values(20, a=WELL, b=WELL), VERSION, do("offline"), values(3, a=WARNING, b=WELL), values(3, a=CRITICAL, b=WELL),
             # as if the older event was still in the first queue when it is read; another alert has it read
             sql(f"DELETE FROM aclk_queue WHERE {queued}"),
             sql(f"INSERT INTO alert_queue (host_id, health_log_id, unique_id, alarm_id, status, date_scheduled) SELECT host_id, health_log_id, {warning}, alarm_id, 3, unixepoch() FROM health_log WHERE name = 'one'"),
             *(sql(f"CREATE TRIGGER moved_{what} {moved.format(what)}") for what in events), values(20, a=CRITICAL, b=WARNING), *(sql(f"DROP TRIGGER moved_{what}") for what in events),
             do("online"), values(20, a=CRITICAL, b=WARNING), VERSION]

    def expect():
        assert [status for _, status in at(seen, "one")] == ["CLEAR", "WARNING", "CRITICAL", "CLEAR", "CRITICAL"], at(seen)
        assert {(name, status) for _, name, _, status in seen.states()} == {("one", "CRITICAL"), ("other", "WARNING")}, at(seen)

    return [steps], [ONE, alert("other", "calc: $value", *LEVELS, on="test.b")], expect


def unsendable(root, seen):
    """An event whose transition is not in the tables any more can never be sent. It goes after an hour, not before."""
    lost = "INSERT INTO aclk_queue (host_id, health_log_id, unique_id, date_created) SELECT host_id, {}, 1, unixepoch() - {} FROM health_log LIMIT 1"
    steps = [chart(), *KNOWN, values(30, a=WARNING), sql(lost.format(1001, 7200)), sql(lost.format(1002, 60)), values(3560, a=WARNING), sql(lost.format(1004, 60)),
             values(60, a=CRITICAL), VERSION]

    def expect():
        left_over = [json.loads(line.split(" ", 1)[1])["health_log_id"] for line in outside.rows(root) if line.startswith("aclk_queue")]
        assert left_over == [1004], left_over
        assert {status for *_, status in seen.states()} == {"CRITICAL"}

    return [steps], [ONE], expect


def rows_first(root, seen):
    """Cloud asks for the alerts while rows of the tables are not written yet: it gets them after that."""
    steps = [STEPS, chart(), chart("test.b"), *KNOWN, values(PART, a=100, b=100), SAVE, values(PART, a=100, b=100), {"do": "free", "chart": "test.b"}, do("snapshot"), values(PART, a=100), STATE, SAVE,
             values(PART, a=100), STATE, VERSION]

    def expect():
        assert [node[1]["alert-snapshot-count"] for node, in seen.states_said] == [0, 1] and seen.sizes == [(1, 1, 2)]

    return [steps], [ONE, TWO], expect


def tables_that_fail(root, seen):
    """Cloud wants all alerts, and the table for that cannot be written. The node is evaluated and people are told all the same, and Cloud gets them later."""
    steps = [chart(), *KNOWN, values(30, a=WELL), sql("CREATE TRIGGER fails BEFORE INSERT ON alert_version BEGIN SELECT RAISE(ABORT, 'a disk that is full'); END"), do("snapshot"), values(20, a=WELL),
             values(20, a=CRITICAL), values(20, a=WELL), values(20, a=CRITICAL), STATE, sql("DROP TRIGGER fails"), values(5, a=CRITICAL), VERSION, STATE,
             refuse("writes"), do("snapshot"), values(25, a=CRITICAL), values(20, a=WELL), values(20, a=WARNING), STATE, refuse("nothing"), values(30, a=WARNING), do("snapshot"), values(5, a=WARNING), VERSION, STATE]

    def expect():
        levels = [(r["to"], r["when"] - START) for r in scenario.records(root / "trace.jsonl", "entry")][4:]
        assert levels == [("CRITICAL", 51), ("CLEAR", 71), ("CRITICAL", 91), ("CLEAR", 141), ("WARNING", 161)], levels
        assert [r["outcome"] for r in scenario.records(root / "trace.jsonl", "notify")][1:] == ["sent"] * 5
        counts = [node[1]["alert-snapshot-count"] for node, in seen.states_said]
        assert counts[:3] == [0, 1, 1] and counts[3] >= 2, counts
        assert {status for *_, status in seen.states()} == {"WARNING"}

    return [steps], [ONE], expect


def not_noted(root, seen):
    """Nobody at Cloud wants the events, and it cannot be noted that they count as sent. They stay, or the sums would be equal and Cloud would never hear of them."""
    steps = [chart(), do("know"), do("online"), sql("CREATE TRIGGER fails BEFORE INSERT ON alert_version BEGIN SELECT RAISE(ABORT, 'a disk that is full'); END"), values(30, a=CRITICAL),
             sql("DROP TRIGGER fails"), do("stream", versions=[0]), values(20, a=CRITICAL), VERSION, STATE]

    def expect():
        assert seen.states() == [("unittest", "one", "test.a", "CRITICAL")], seen.states()

    return [steps], [ONE], expect


def refused_definition(root, seen):
    """The definition of an edited alert that is refused does not count as sent: it comes when the alert is saved like that again."""
    def edit(info):
        return [config("update", "new", json.dumps(form("new", info=info))), values(5, a=WARNING)]

    steps = [chart(), *KNOWN, values(30, a=WARNING), config("add", "new", json.dumps(form("new"))), values(5, a=WARNING), do("refuse", times=1), *edit("lost"), *edit("II"), *edit("lost"), *edit("II")]

    def expect():
        # each once
        assert [one["info"] for one in seen.configs.values() if one["template"] == "new"][1:] == ["II", "lost"]

    return [steps], [ONE], expect


def rows_of_no_node(root, seen):
    """What waits for a node that is not there any more is deleted."""
    waits = "INSERT INTO alert_queue (host_id, health_log_id, unique_id, alarm_id, status, date_scheduled) VALUES (zeroblob(16), 1, 1, 1, 3, 1)"
    steps = [STEPS, chart(), sql(waits), values(30, a=WELL), SAVE, pause(2000), SAVE]

    def expect():
        assert not [line for line in outside.rows(root) if line.startswith("alert_queue")]

    return [steps], [ONE], expect


def slow_push(root, seen):
    """A snapshot is due, and the push that sends it does not come: the node waits, so that the snapshot is of one moment. Without Cloud it goes on."""
    steps = [chart(), *KNOWN, values(30, a=WELL),
             do("hold"), do("snapshot"), values(3, a=WELL), values(20, a=CRITICAL), STATE, do("hold", on=0), values(15, a=CRITICAL), VERSION, STATE,
             do("hold"), do("snapshot"), values(3, a=CRITICAL), values(20, a=WELL), do("offline"), values(15, a=WELL),
             do("hold", on=0), do("online"), values(20, a=WELL), VERSION, STATE]

    def expect():
        levels = [(r["to"], r["when"] - START) for r in scenario.records(root / "trace.jsonl", "entry")][4:]
        assert levels == [("CRITICAL", 62), ("CLEAR", 100)], levels
        assert [node[1]["alert-snapshot-count"] for node, in seen.states_said] == [0, 1, 2]
        assert {status for *_, status in seen.states()} == {"CLEAR"}

    return [steps], [ONE], expect


def asked_twice(root, seen):
    """Cloud asks again when the first snapshot is ready and only waits for its push: that one is for both, and is not put off."""
    steps = [chart(), *KNOWN, values(30, a=WELL),
             do("hold"), do("snapshot"), values(20, a=WELL), do("snapshot"), values(1, a=WELL), do("hold", on=0), values(4, a=WELL), STATE, values(20, a=WELL), STATE]

    def expect():
        assert [node[1]["alert-snapshot-count"] for node, in seen.states_said] == [1, 1]

    return [steps], [ONE], expect


def loading(root, seen):
    """The Agent starts again, and a node that Cloud knows is still loading: nothing is sent of it, and what waits is kept."""
    child = {"do": "node", "node": "child", "labels": {}}
    first = [STEPS, chart(), child, chart(node="child"), *KNOWN, values(30, a=WELL, child__a=WELL), SAVE, values(5, a=WELL, child__a=WELL),
             do("offline"), values(10, a=WARNING, child__a=WARNING), SAVE]
    second = [STEPS, {"do": "load_nodes"}, child, chart(), back(seen, "child"), values(30, a=WARNING), SAVE, values(LONG, a=WARNING), STATE]

    def expect():
        assert seen.states() == [("child", "one", "test.a", "CLEAR"), ("unittest", "one", "test.a", "WARNING")], seen.states()

    return [first, second], [ONE], expect


def archived(root, seen):
    """A node is archived while its events wait: nothing is sent of it, and they count as sent. It comes back in the same connection."""
    stream_conf(root)
    child, archive = chart(node="child"), {"do": "archive", "node": "child"}
    steps = [chart(), connect(), child, *KNOWN, values(30, a=WELL, child__a=WELL), do("offline"), values(10, a=WARNING, child__a=WARNING), disconnect(), archive, STATE, do("online"),
             values(LONG, a=WARNING), STATE, connect(), child, values(30, a=WARNING, child__a=CRITICAL), STATE,
             # what counts as sent was not, so the sums differ until Cloud asks
             do("snapshot"), values(20, a=WARNING, child__a=CRITICAL), VERSION, STATE]

    def expect():
        ids = {name: id for id, name in seen.nodes.items()}
        away = [entry["sent"] - START for entry in seen.entries if entry["node_id"] == ids["child"] and 30 < entry["sent"] - START <= 40 + LONG]
        assert not away and seen.states() == [("child", "one", "test.a", "CRITICAL"), ("child", "two", "test.a", "CRITICAL"), ("unittest", "one", "test.a", "WARNING"), ("unittest", "two", "test.a", "WARNING")], (away, seen.states())

    return [steps], [ONE, TWO], expect


def leaves_before_the_snapshot(root, seen):
    """A child goes while a snapshot of it is about to be sent, with and without a connection to Cloud. That does not end its alert, so nobody is told so. Cloud gets the snapshot when the child is back."""
    stream_conf(root)
    child, on, off = chart(node="child"), values(30, a=WELL, child__a=CRITICAL), values(20, a=WELL)
    steps = [chart(), connect(), child, *KNOWN, on, do("hold"), do("snapshot"), values(1, a=WELL, child__a=CRITICAL), disconnect(), do("hold", on=0), off, VERSION, STATE, connect(), child, on, VERSION, STATE,
             do("snapshot"), do("offline"), values(3, a=WELL, child__a=CRITICAL), disconnect(), off, do("online"), off, VERSION, STATE, connect(), child, on, VERSION, STATE]

    def expect():
        assert seen.steps_told() == [("one", "test.a", "CLEAR", "CRITICAL")] and seen.states()[0] == ("child", "one", "test.a", "CRITICAL"), (seen.told, seen.states())
        counts = [node["alert-snapshot-count"] for state in seen.states_said for name, node in state if name == "child"]
        assert counts == [0, 1, 1, 2], counts

    return [steps], [ONE], expect


def reload_before_the_snapshot(root, seen):
    """The rules are read again while a snapshot is about to be sent: it is of the alerts that were made anew."""
    steps = [chart(), *KNOWN, values(30, a=CRITICAL), do("hold"), do("snapshot"), values(1, a=CRITICAL), {"do": "reload"}, do("hold", on=0), values(30, a=CRITICAL), VERSION, STATE]

    def expect():
        assert seen.snapshots == 1 and "CLEAR" not in [status for *_, status in seen.steps_told()], seen.told
        assert seen.states() == [("unittest", "one", "test.a", "CRITICAL")], seen.states()

    return [steps], [ONE], expect


def archived_before_the_snapshot(root, seen):
    """The same, and the child stays away until it is archived. When it is back its alerts are evaluated, though Cloud asks for nothing."""
    stream_conf(root)
    child = chart(node="child")
    steps = [chart(), connect(), child, *KNOWN, values(30, a=WELL, child__a=WELL), do("hold"), do("snapshot"), values(3, a=WELL, child__a=WELL), disconnect(), {"do": "archive", "node": "child"}, do("hold", on=0),
             values(30, a=WELL), connect(), child, values(60, a=WELL, child__a=CRITICAL), VERSION, STATE]

    def expect():
        assert seen.states()[0] == ("child", "one", "test.a", "CRITICAL"), seen.states()

    return [steps], [ONE], expect


# --- values that seldom occur ---

def odd_events(root, seen):
    """Values that the engine does not write, or seldom. Both ways to send them write the same."""
    details = [{"new_value": "9e999", "old_value": "-9e999"}, {"new_value": "NULL", "old_value": "NULL"}, {"new_value": "-0.0", "old_value": "1e-320"}, {"new_value": "1.7976931348623157e308", "old_value": "0.1"},
               {"duration": "-1", "non_clear_duration": "4294967296"}, {"duration": "4294967295", "non_clear_duration": "-9223372036854775808"}, {"new_status": "7", "old_status": "-7"}, {"old_status": "NULL"},
               {"new_status": "-1", "old_status": "0"}, {"info": "NULL", "summary": "NULL"}, {"info": "''", "summary": "'a' || char(0) || 'b'"}, {"info": "CAST(x'fffe41' AS TEXT)"},
               {"transition_id": "x'0102'"}, {"transition_id": "NULL"}, {"flags": "-1"}, {"flags": "0"}, {"delay": "-5", "delay_up_to_timestamp": "-1", "last_repeat": "9223372036854775807"},
               {"alarm_event_id": "4294967296", "exec_code": "NULL"}, {"when_key": "0"}, {"when_key": "-5"}]
    logs = [{"recipient": "'silent'"}, {"recipient": "'silently'"}, {"recipient": "NULL"}, {"exec": "''"}, {"exec": "NULL"}, {"exec": "'/bin/x'"}, {"units": "NULL"}, {"units": "'seconds'"}, {"units": "'%'"},
            {"chart_context": "NULL", "chart_name": "NULL"}, {"chart_context": "printf('%.300c', 'c')"}, {"chart_name": "'n' || char(0)"}]
    sources = ["NULL", "''", "'line=3,file=/a/b.conf'", "'line=3'", "'user=x,line=1,file=/health.d/c.conf'", "'no source'", "'line=3,file=/a' || char(0) || 'b'"]
    count = len(details) + len(logs) + len(sources)
    odd = []
    for n, columns in enumerate(details):
        odd.append(f"UPDATE health_log_detail SET {', '.join(f'{name} = {value}' for name, value in columns.items())} WHERE unique_id = {LAST.format(f'n{n}')}")
    for n, columns in enumerate(logs, len(details)):
        odd.append(f"UPDATE health_log SET {', '.join(f'{name} = {value}' for name, value in columns.items())} WHERE name = 'n{n}'")
    for n, source in enumerate(sources, len(details) + len(logs)):
        odd.append(f"UPDATE alert_hash SET source = {source} WHERE alarm = 'n{n}'")
    rules = [alert(f"n{n}", "calc: $value", *LEVELS, "units: MB", f"info: I{n}", f"summary: S{n}") for n in range(count)]
    steps = [chart(), *KNOWN, values(30, a=WELL), do("offline"), values(5, a=WARNING), *map(sql, odd), {"do": "timezone", "name": "America/St_Johns", "short": "NST", "offset": -12600}, do("online"), values(5, a=WARNING),
             STATE, {"do": "timezone", "name": "Asia/Kathmandu", "short": "+0545", "offset": 20700}, do("snapshot"), values(5, a=WARNING), STATE]
    return [steps], rules, None


COLUMNS = ("alarm template on_key class component type os hosts lookup every units calc families plugin module charts green red warn crit exec to_key info delay options repeat host_labels "
           "p_db_lookup_dimensions p_db_lookup_method source chart_labels summary").split()
NUMBERS = {"p_db_lookup_options": 6, "p_db_lookup_after": -600, "p_db_lookup_before": -10, "p_update_every": 5}


def odd_definitions(root, seen):
    """Each column of a definition has its own field, also when it is empty or missing. No lookup means no fields of it."""
    whole = {**{name: f"'{name}'" for name in COLUMNS}, **{name: str(number) for name, number in NUMBERS.items()}}
    rows = [whole] + [{**whole, name: value} for name in whole for value in ("NULL", "''")]
    rows += [{**whole, "p_db_lookup_options": str(1 << n)} for n in range(32)] + [{**whole, "p_db_lookup_options": value} for value in ("0", "-1", "4294967295")]
    rows += [{**whole, "p_db_lookup_after": value} for value in ("0", "2147483648", "-2147483649", "'text'")] + [{**whole, "p_update_every": value} for value in ("-1", "0", "4294967296", "1.5")]
    rows += [{**whole, "p_db_lookup_before": "2147483647"}, {**whole, "info": "'a' || char(0) || 'b'"}, {**whole, "info": "CAST(x'fffe41' AS TEXT)"}, {**whole, "green": "12.5", "red": "-0.0"},
             {name: "NULL" for name in whole}, {name: "''" for name in whole}]
    steps = [chart(), *KNOWN, values(3, a=10)]
    for n, row in enumerate(rows):
        steps.append(sql(f"INSERT INTO alert_hash (hash_id, {', '.join(row)}) VALUES (x'{n:032x}', {', '.join(row.values())})"))
    return [[*steps, do("configs")]], [ONE], None


# --- a crash ---

def crash_after(count):
    """The Agent ends right after a message, before it notes that. The next one may say it again, and people hear nothing twice."""
    def case(root, seen):
        rules = [alert(f"n{n}", "calc: $value", *LEVELS) for n in range(60)]
        first = [{"do": "start", "save": True}, chart(), *KNOWN, do("offline"), values(20, a=WARNING), do("online"), do("crash", after=count), values(20, a=WARNING)]
        second = [chart(), values(15, a=WARNING), back(seen), values(20, a=WARNING), VERSION, values(20, a=WELL), VERSION]

        def expect():
            nobody_is_told_twice(seen)
            assert len(seen.told) == 120

        return [first, second], rules, expect

    case.__name__ = f"crash_after_{count}"
    return case


def crash_in_a_snapshot(root, seen):
    """Cloud has a part of a snapshot. After the restart the sums differ or not, and it has all alerts in the end."""
    rules = [alert(f"t{n}", "calc: $value", *LEVELS, on="test.context", kind="template") for n in range(50)]
    charts = [chart(f"test.c{n}") for n in range(30)]
    run = {"do": "run", "n": 25, "set": {f"test.c{n}": {"value": WARNING} for n in range(30)}}
    first = [{"do": "start", "save": True}, *charts, do("know"), do("online"), run, do("crash", after=1), do("stream", versions=[2]), run]
    second = [*charts, run, back(seen), run, VERSION]

    def expect():
        assert seen.sizes[0] == (1, 2, 1000) and len(seen.alerts) == 1500

    return [first, second], rules, expect


def crash_after_a_definition(root, seen):
    first = [{"do": "start", "save": True}, chart(), *KNOWN, values(20, a=WARNING), do("crash", after=1), do("configs"), values(1, a=WARNING)]
    second = [chart(), values(15, a=WARNING), back(seen), values(20, a=WELL), do("configs"), VERSION]
    return [first, second], [ONE], lambda: nobody_is_told_twice(seen)


# --- all cases ---

CASES = [requests_of_cloud, before_the_stream, health_is_off, edited_definitions, refused_events, too_big, offline_in_the_middle, refused_snapshots, unread_snapshot, *map(waiting, (49, 50, 51, 501)), *map(not_asked_for, (50, 501)),
         *map(snapshot_of, (1, 999, 1000, 1001, 2000)), no_alerts, queue, newer_event, unsendable, rows_first, tables_that_fail, not_noted, refused_definition, rows_of_no_node, slow_push, leaves_before_the_snapshot, reload_before_the_snapshot, archived_before_the_snapshot, asked_twice, loading, archived, odd_events, odd_definitions]
CRASHES = [*map(crash_after, (1, 2, 49, 50, 51, 60)), crash_in_a_snapshot, crash_after_a_definition]


def short(lines):
    """Of each message: when it came, what it says of which alert, and a digest of its fields; the other lines of Cloud as they are. Of the rest one digest."""
    rest, found = hashlib.sha256(), []
    for line in lines:
        record = json.loads(line) if line.startswith("{") else {"r": ""}
        if record["r"] == "cloud":
            text = json.dumps(record["fields"])
            first = {number: value for number, _, value in record["fields"]}
            about = [first.get(number) for number in {"AlarmLogEntry": (4, 3, 18, 17), "AlarmSnapshot": (6, 4)}.get(record["name"], ())]
            found.append(f"{record['now'] - START} {record['name']} {json.dumps(about)} {hashlib.sha256(text.encode()).hexdigest()[:12]}\n")
        elif record["r"].startswith("cloud"):
            found.append(line)
        else:
            rest.update(line.encode("utf-8", "surrogateescape"))
    # long lists are alike
    if len(found) > 300:
        found = [f"{len(found)} lines {hashlib.sha256(''.join(found).encode()).hexdigest()}\n"]
    return [*found, f"rest {rest.hexdigest()}\n"]


def play_case(program, root, engine, case, kinds=KINDS):
    root.mkdir()
    seen = Seen()
    runs, rules, expect = case(root, seen)
    found = left(program, root, engine, runs, rules, kinds, seen=seen if expect else None)
    if expect:
        expect()
    return without_time_of_definitions(found) if any(steps[0] is STEPS for steps in runs) else found


@pytest.mark.parametrize("case", CASES, ids=lambda case: case.__name__)
def test_case(pytestconfig, tmp_path, case):
    if not pytestconfig.getoption("--agent"):
        pytest.skip("no --agent given")
    check_all(pytestconfig, f"cloud_{case.__name__}", lambda program, name, engine: play_case(program, tmp_path / name, engine, case), short)


@pytest.mark.parametrize("case", CRASHES, ids=lambda case: case.__name__)
def test_crash(pytestconfig, tmp_path, case):
    """Judged by Cloud alone: how much of a batch is said again after a crash is not laid down."""
    if not pytestconfig.getoption("--agent"):
        pytest.skip("no --agent given")
    play_case(pytestconfig.getoption("--agent"), tmp_path / "rust", "rust", case)


def test_busy_nodes(pytestconfig, tmp_path):
    """Somebody tries to remove the nodes, and they stay after all. What Cloud asks for meanwhile waits for that, and is not lost."""
    if not pytestconfig.getoption("--agent"):
        pytest.skip("no --agent given")

    asked = [do("stream", versions=[5]), message("SendAlarmCheckpoint", (1, FIRST_NODE), (2, CLAIM), (3, 5)), message("SendAlarmSnapshot", (1, FIRST_NODE), (2, CLAIM), (5, CLAIM))]
    # for nobody, or for the Agent itself: these do not wait
    others = [message("SendAlarmCheckpoint", (1, CHILD), (2, CLAIM), (3, 5)), message("SendAlarmCheckpoint", (1, FIRST_NODE), (2, CHILD), (3, 5)), do("configs")]
    steps = [chart(), do("know"), do("online"), values(20, a=WELL), do("busy"), *asked, *others, STATE, do("busy", on=0), STATE, values(20, a=WELL), do("snapshot"), do("busy"), do("busy", on=0), values(5, a=WELL), STATE]
    trace = scenario.play(pytestconfig.getoption("--agent"), tmp_path / "rust", [{"do": "start", "at": START, "save": True}, *steps], {"a.conf": ONE + TWO})
    assert [record["name"] for record in scenario.records(trace, "cloud_later")] == ["StartAlarmStreaming", "SendAlarmCheckpoint", "SendAlarmSnapshot"]
    seen = Seen().play(trace)
    said = [(node["updates"], node["checkpoint-count"], node["alert-snapshot-count"]) for (_, node), in seen.states_said]
    # three requests at once get one snapshot
    assert said == [(0, 0, 0), (1, 3, 0), (1, 4, 2)], said
    assert len(seen.configs) == 2 and {status for *_, status in seen.states()} == {"CLEAR"}


def test_values_of_events(pytestconfig, tmp_path):
    """What the stored digests of the odd events say, in words."""
    if not pytestconfig.getoption("--agent"):
        pytest.skip("no --agent given")
    play_case(pytestconfig.getoption("--agent"), tmp_path / "rust", "rust", odd_events)
    alone, together = {}, {}
    for record in scenario.records(tmp_path / "rust/trace.jsonl", "cloud"):
        data = bytes.fromhex(record["hex"])
        if record["name"] == "AlarmLogEntry":
            entry = decode("AlarmLogEntry", data, "replace")
            alone[entry["name"]] = entry
        elif record["name"] == "AlarmSnapshot":
            together = {entry["name"]: entry for entry in decode("AlarmSnapshot", data, "replace")["alarms"]}
    assert (alone["n0"]["value_string"], alone["n0"]["old_value_string"]) == ("infinite", "-infinite") and alone["n0"]["value"] > 1e308 > 0 > alone["n0"]["old_value"]
    assert (alone["n1"]["value_string"], alone["n1"]["value"], alone["n4"]["duration"], alone["n4"]["non_clear_duration"]) == ("-", 0, 0, (1 << 32) - 1)
    assert alone["n10"]["summary"] == "a" and alone["n12"]["transition_id"] == "" and alone["n16"]["delay"] == (1 << 64) - 5
    assert alone["n20"]["silenced"] == alone["n21"]["silenced"] == 1 and alone["n22"]["silenced"] == 0
    assert {entry["utc_offset"] for entry in alone.values() if entry["old_status"] == "CLEAR"} == {(1 << 64) - 12600}
    for name, entry in together.items():
        mine = {**alone[name], "utc_offset": 20700, "timezone": "+0545"}
        assert {**entry, "alert_version": 0} == {**mine, "alert_version": 0}, name


def test_hash_of_definitions(pytestconfig, tmp_path):
    """A definition goes back under the hash as Cloud wrote it, in each form in which the Agent reads an id."""
    if not pytestconfig.getoption("--agent"):
        pytest.skip("no --agent given")
    ask, whole = "SendAlarmConfiguration", "000000ab-0000-0000-0000-0000000000cd"
    plain = whole.replace("-", "")
    forms = [whole, whole.upper(), plain, whole + "0", plain + " more", "-00-00-00-" + plain[6:]]
    others = [whole[:-1], whole.replace("-", "", 1), "{" + whole + "}", "0" + plain]
    steps = [chart(), *KNOWN, sql(f"INSERT INTO alert_hash (hash_id, alarm) VALUES (x'{plain}', 'it')"), *(message(ask, (1, text)) for text in [*forms, *others, whole + "\0more"]), values(1, a=WELL)]
    for option, engine in ("--agent", "rust"), ("--reference", "c"):
        if program := pytestconfig.getoption(option):
            root = tmp_path / engine
            root.mkdir()
            left(program, root, engine, [steps], [ONE])
            sent = [bytes.fromhex(record["hex"]) for record in scenario.records(root / "trace.jsonl", "cloud") if record["name"] == "ProvideAlarmConfiguration"]
            assert sent == [outside.encode([[1, 2, text], [2, 2, [[1, 2, "it"]]]]) for text in [*forms, whole]], engine


def test_log_of_definitions(pytestconfig, tmp_path):
    """The log names a definition that Cloud asks for and nobody has, as Cloud wrote it, and a request that cannot be read. An id that is none is not worth a line."""
    if not pytestconfig.getoption("--agent"):
        pytest.skip("no --agent given")
    ask, unknown = "SendAlarmConfiguration", "0" * 30 + "AF"
    steps = [chart(), message(ask, (1, unknown)), *KNOWN, message(ask, (1, unknown)), message(ask, (1, unknown + " more")), message(ask, (1, "no id")), message(ask), raw_message(ask, b"\x0a\xff"), values(3, a=WELL)]
    missing = "ACLK STA [ID (unittest)]: Alert config for {} not found."
    unreadable = [f"Error parsing {ask}", f"Error processing message of type '{ask}'"]
    for option, engine in ("--agent", "rust"), ("--reference", "c"):
        if program := pytestconfig.getoption(option):
            root = tmp_path / engine
            root.mkdir()
            left(program, root, engine, [steps], [ONE])
            log = open(root / "agent.log", encoding="utf-8", errors="replace")
            said = [found.groups() for line in log if (found := re.search(r'source=(\w+) level=(\w+) .*msg="(ACLK STA .*|Error p.*)"', re.sub(r"\[[0-9a-f-]{36} ", "[ID ", line)))]
            assert said == [("access", "warning", missing.format(text)) for text in (unknown, unknown + " more")] + [("daemon", "error", text) for text in unreadable * 2], engine


# --- at random ---

def more_requests(draw):
    """Steps of Cloud, also what goes wrong."""
    kind = draw.random()
    if kind < 0.4:
        return [requests(draw)]
    if kind < 0.6:
        return [do("refuse", after=draw.choice([0, 0, 1, 5]), times=draw.choice([1, 3, 60]), **({"too_big": 1} if draw.random() < 0.3 else {}))]
    if kind < 0.7:
        return [do("offline", after=draw.choice([1, 2, 7]))]
    if kind < 0.75:
        return [do("snapshot")]
    if kind < 0.8:
        return [STATE]
    names = {"StartAlarmStreaming": [[1, 2, FIRST_NODE], [5, 0, 2]], "SendAlarmCheckpoint": [[1, 2, FIRST_NODE], [2, 2, CLAIM], [3, 0, 2]], "SendAlarmSnapshot": [[1, 2, FIRST_NODE], [2, 2, CLAIM]]}
    name = draw.choice(list(names))
    data = bytearray(outside.encode(names[name]))
    for _ in range(draw.choice([0, 1, 1, 3])):
        data[draw.randrange(len(data))] = draw.randrange(256)
    return [raw_message(name, bytes(data[:draw.choice([len(data), len(data), draw.randrange(len(data))])]))]


def with_cloud(draw, steps):
    first = next(i for i, step in enumerate(steps) if step["do"] == "run")
    found = [*steps[:first + 1], do("know"), do("online"), do("stream")]
    for step in steps[first + 1:]:
        found.append(step)
        if draw.random() < 0.6:
            found += more_requests(draw)
    if draw.random() < 0.3 and steps[0].get("save"):
        # between two steps: how much of a batch is said again is not laid down, see test_crash
        found.insert(draw.randrange(first + 4, len(found) + 1), {"do": "crash"})
    return [*found, do("online"), do("refuse", times=0), do("stream"), {"do": "run", "n": 20}, do("snapshot"), {"do": "run", "n": 5}, do("configs"), STATE, VERSION]


@pytest.mark.reference
@pytest.mark.parametrize("part", range(8))
def test_random_requests(pytestconfig, agents, tmp_path, part):  # noqa: F811
    agent, reference = agents
    count, failed, sent = pytestconfig.getoption("--count") // 200, [], collections.Counter()
    assert count >= 8, "nothing would be played"
    for number in range(part, count, 8):
        draw = random.Random(f"cloud {pytestconfig.getoption('--seed')} {number}")
        runs, alerts, conf = random_engine.scenario(draw)
        difference, c = outside.play_on_both(agent, reference, tmp_path / str(number), [with_cloud(draw, steps) for steps in one_after_another(runs)], alerts, conf)
        sent.update(record["name"] for record in scenario.records(c, "cloud", "cloud_refused"))
        if difference:
            failed.append(f"{number}, {difference}")
    assert not failed, "\n".join(failed[:5])
    assert sent["AlarmLogEntry"] and sent["AlarmSnapshot"] and sent["ProvideAlarmConfiguration"], sent


@pytest.mark.parametrize("number", range(6))
def test_nothing_is_lost(pytestconfig, tmp_path, number):
    """Values walk while messages are refused and the connection comes and goes. Without any snapshot Cloud has the same alerts in the end, and each start of an alert
    has one end for people."""
    if not pytestconfig.getoption("--agent"):
        pytest.skip("no --agent given")

    def case(root, seen):
        draw = random.Random(f"walk {pytestconfig.getoption('--seed')} {number}")
        names = "a", "b", "child__a"

        def walk():
            return values(draw.choice([1, 2, 7, 12, 30]), **{name: draw.choice([WELL, WARNING, CRITICAL]) for name in names})

        steps = [chart(), chart("test.b"), {"do": "node", "node": "child", "labels": {}}, chart(node="child"), *KNOWN]
        # of what happens without a connection Cloud hears only the last, so the length of a run is the time with one
        online, walks_online = True, 0
        while walks_online < 25:
            walks_online += online
            what = draw.choice([[], [], [do("refuse", after=draw.choice([0, 1, 4]), times=draw.choice([1, 2, 20]))], [do("offline", after=draw.choice([1, 3]))], [do("offline")], [do("online")]])
            if what and what[0]["what"] != "refuse":
                online = what[0]["what"] == "online"
            steps += [walk(), *what]
        steps += [do("online"), do("refuse", times=0), values(LONG, a=WARNING, b=WELL, child__a=CRITICAL), VERSION, STATE]

        def expect():
            assert not seen.snapshots and len(seen.entries) > 50
            assert {(node, chart, status) for node, _, chart, status in seen.states()} == {("child", "test.a", "CRITICAL"), ("unittest", "test.a", "WARNING"), ("unittest", "test.b", "CLEAR")}
            nobody_is_told_twice(seen)

        return [steps], [*FIVE, TWO], expect

    play_case(pytestconfig.getoption("--agent"), tmp_path / "rust", "rust", case)


# --- threads ---

QUICK = """
groups:
  - name: quick
    interval: 1s
    rules:
      - {alert: walks, expr: 'max by (__netdata_instance) (test_context{netdata_dimension_name="value"})', warning: {above: 5}, critical: {above: 50}}
"""


@pytest.mark.rules
@pytest.mark.parametrize("number", range(2))
def test_threads(pytestconfig, tmp_path, number):
    """Health, the thread that writes rows, the push and the rules of alerts.d go on side by side, as in the Agent, while Cloud asks for snapshots again and again.
    No two runs are the same, so only the end is looked at: Cloud has what the Agent has, and no event is left. In every other run the connection breaks too.
    Health sleeps 10 seconds while a snapshot is made, so `late` says nothing here."""
    if not pytestconfig.getoption("--agent"):
        pytest.skip("no --agent given")
    draw = random.Random(f"threads {pytestconfig.getoption('--seed')} {number}")
    is_breaking = number % 2
    charts = [f"test.c{n}" for n in range(12)]
    rules = [alert(f"t{n}", "calc: $value", *LEVELS, on="test.context", kind="template") for n in range(6)]

    def walk(seconds, level=None):
        return {"do": "run", "n": seconds, "set": {id: {"value": level or draw.choice([WELL, WARNING, CRITICAL])} for id in charts}}

    steps = [{"do": "start", "at": START, "save": True, "metasync": "free"}, *map(chart, charts), *KNOWN, walk(15), do("threads")]
    for _ in range(120):
        # the metadata thread goes by the clock of the computer: without `SAVE`, health would wait very long for the rows of the deleted chart
        steps += [walk(draw.choice([1, 2, 11, 15])), SAVE]
        steps += draw.choice([[], [do("snapshot")], [do("snapshot")], [do("snapshot"), {"do": "free", "chart": charts[0]}, chart(charts[0])], *[[do("offline"), walk(3), do("online")], [do("refuse", after=2, times=5)]] * is_breaking])
    steps += [do("online"), do("refuse", times=0), walk(20, CRITICAL), SAVE, do("threads", on=0), walk(LONG, CRITICAL), STATE, VERSION]
    root = tmp_path / "rust"
    trace = scenario.play(pytestconfig.getoption("--agent"), root, steps, {"a.conf": "".join(rules)}, rules={"a.yaml": QUICK})
    seen = Seen().play(trace)
    (_, state), = seen.states_said[-1]
    assert state["alert-version"] == sum(entry["when"] for entry in seen.alerts.values()) and state["alert-snapshot-count"] > 5
    assert {status for *_, status in seen.states()} == {"CRITICAL"} and len(seen.alerts) >= 12 * 6, seen.states()
    left_over = [line for line in outside.rows(root) if line.startswith(("alert_queue", "aclk_queue"))]
    assert not left_over, left_over[:3]


@pytest.mark.parametrize("number", range(3))
def test_the_first_request(pytestconfig, tmp_path, number):
    """Cloud wants the events of the nodes from now on, while the push takes those that wait as sent, since nobody wanted them. Cloud gets them one way or the other."""
    if not pytestconfig.getoption("--agent"):
        pytest.skip("no --agent given")
    draw = random.Random(f"first request {pytestconfig.getoption('--seed')} {number}")
    children = ["child0", "child1", "child2"]
    levels = {"a": WARNING, **{f"{child}__a": WARNING for child in children}}
    # the steps `hold` do nothing here but take a moment
    for run in range(40):
        steps = [{"do": "start", "at": START, "save": True}, chart(), *(step for child in children for step in ({"do": "node", "node": child, "labels": {}}, chart(node=child))),
                 do("know"), values(15, **levels), do("threads"), do("online"), *[do("hold", on=0)] * draw.randint(0, 100), do("stream", versions=[0] * 4), values(3, **levels), pause(20),
                 do("threads", on=0), values(20, **levels), VERSION]
        trace = scenario.play(pytestconfig.getoption("--agent"), tmp_path / f"rust{run}", steps, {"a.conf": ONE})
        assert [status for *_, status in Seen().play(trace).states()] == ["WARNING"] * 4


def test_back_from_the_archive(pytestconfig, tmp_path):
    """A node was archived while its events waited, and the push takes them as sent. Meanwhile the node is back and Cloud, which remembers it, asks for its events."""
    if not pytestconfig.getoption("--agent"):
        pytest.skip("no --agent given")
    draw = random.Random(f"back from the archive {pytestconfig.getoption('--seed')}")
    charts = [chart(f"test.c{n}", node="child") for n in range(40)]

    def all_are(seconds, level):
        return {"do": "run", "n": seconds, "set": {f"child:test.c{n}": {"value": level, "limit": 1000} for n in range(40)}}

    # each alert is well since the first evaluation
    remembered = 40 * (START + 10)
    for run in range(40):
        steps = [{"do": "start", "at": START, "save": True}, chart(), connect(), *charts, *KNOWN, all_are(30, WELL), do("offline"), all_are(3, CRITICAL), disconnect(), {"do": "archive", "node": "child"},
                 do("threads"), do("online"), *[do("hold", on=0)] * draw.randint(0, 100), connect(), do("stream", versions=[1, remembered]), do("threads", on=0), *charts, all_are(60, CRITICAL), VERSION]
        root = tmp_path / f"rust{run}"
        root.mkdir()
        stream_conf(root)
        trace = scenario.play(pytestconfig.getoption("--agent"), root, steps, {"a.conf": alert("one", "calc: $value", *LEVELS, on="test.context", kind="template")})
        assert {status for *_, status in Seen().play(trace).states()} == {"CRITICAL"}


@pytest.mark.rules
@pytest.mark.parametrize("number", range(4))
def test_events_of_two_threads(pytestconfig, tmp_path, number):
    """An alert of alerts.d changes, and one of health.d changes some more times around it. Then nothing happens for some seconds: health reads the queue while the other
    thread writes its event, and must not miss it."""
    if not pytestconfig.getoption("--agent"):
        pytest.skip("no --agent given")
    draw = random.Random(f"two threads {pytestconfig.getoption('--seed')} {number}")
    steps = [{"do": "start", "at": START, "save": True}, chart("test.c0"), chart("test.b", "test.other"), *KNOWN, values(15, c0=WELL, b=WELL), do("threads")]
    for _ in range(100):
        for level in WARNING, CRITICAL:
            steps += [values(1, c0=level, b=draw.choice([WARNING, CRITICAL])) for _ in range(draw.randint(1, 4))]
            # on a busy computer the other thread may write only now: what is lost is still there after some more seconds
            steps += [values(9, c0=level), do("late")] * 2
    trace = scenario.play(pytestconfig.getoption("--agent"), tmp_path / "rust", steps, {"a.conf": alert("one", "calc: $value", *LEVELS, on="test.b")}, rules={"a.yaml": QUICK})
    looks = [(record["now"] - START, record["events"]) for record in scenario.records(trace, "cloud_late")]
    late = [second for first, second in zip(looks[::2], looks[1::2], strict=True) if first[1] and second[1]]
    assert not late, "events that nobody moves on"
    assert len([entry for entry in Seen().play(trace).entries if entry["name"] == "walks"]) >= 20
