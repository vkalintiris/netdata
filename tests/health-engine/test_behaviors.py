# SPDX-License-Identifier: GPL-3.0-or-later
"""What the engine does where a user might expect something else.

Nobody may depend on all of it, but another engine that runs the same alerts has to do the same. A test here fails when
the behavior changes: then change the test together with the documentation in src/health.
"""

import json

import pytest

import scenario

START = 1_700_000_000


def alert(name, *lines, on="test.a", kind="alarm"):
    return "\n".join([f"{kind}: {name}", f"on: {on}", *lines, "to: sysadmin", "", ""])


def chart(id="test.a", dims=("value",), **labels):
    return {"do": "chart", "id": id, "context": "test.context", "labels": labels, "dims": [{"id": d} for d in dims]}


def run(seconds, value=None, dim="value", id="test.a"):
    """Collects one value for some seconds; without a value nothing is collected."""
    return {"do": "run", "n": seconds, **({"set": {id: {dim: value}}} if value is not None else {})}


@pytest.fixture
def history(play):
    def go(alerts, *steps, start=None, charts=None, **more):
        files = alerts if isinstance(alerts, dict) else {"a.conf": alerts}
        return History(play([{"do": "start", "at": START, **(start or {})}, *(charts or [chart()]), *steps], files, **more))

    return go


class History:
    """Per alert: the statuses it had, without the ones it has before it is evaluated, and what became of the messages."""

    def __init__(self, trace):
        self.statuses, self.sent, self.outcomes, self.values, self.messages = {}, {}, {}, {}, {}
        self.delays, self.saved = {}, {}
        names, entries = {}, {}
        for r in scenario.records(trace, "entry", "notify", "eval", "message", "saved"):
            if r["r"] == "entry":
                names[r["a"]] = name = r.get("name", names.get(r["a"]))
                entries[r["e"]] = name, r["to"]
                self.delays.setdefault(name, {})[r["from"], r["to"]] = r["delay"]
                if r["to"] != "UNINITIALIZED" and (r["from"], r["to"]) != ("UNINITIALIZED", "REMOVED"):
                    self.statuses.setdefault(name, []).append(r["to"])
            elif r["r"] == "notify":
                name, status = entries[r["e"]]
                self.outcomes.setdefault(name, []).append((status, r["outcome"]))
                if r["outcome"] == "sent":
                    self.sent.setdefault(name, []).append(status)
            elif r["r"] == "message":
                self.messages.setdefault(entries[r["e"]][0], []).append(r)
            elif r["r"] == "saved":
                if r["e"] in entries:
                    self.saved.setdefault(entries[r["e"]][0], []).append(r)
            elif r["x"] == "calc":
                self.values.setdefault(names[r["a"]], []).append(r.get("v"))


def test_a_missing_value_gives_clear(history):
    """NaN > 80 is false, not unknown: the alert clears when its lookup finds nothing."""
    h = history(alert("a", "lookup: average -10s unaligned of value", "every: 5s", "warn: $this > 80"),
                run(20, 90), {"do": "run", "n": 30, "set": {"test.a": {"value": None, "other": 1}}},
                charts=[chart(dims=("value", "other"))])
    assert h.statuses["a"] == ["WARNING", "CLEAR"]
    assert h.sent["a"] == ["WARNING", "CLEAR"]


def test_a_division_by_zero_gives_undefined(history):
    h = history(alert("a", "calc: $value", "every: 5s", "warn: 10 / $this > 1"), run(20, 5), run(20, 0))
    assert h.statuses["a"] == ["WARNING", "UNDEFINED"]
    assert h.sent["a"] == ["WARNING"]


def test_an_unknown_name_is_false(history):
    h = history(alert("a", "calc: $value", "every: 5s", "warn: $ths > 80"), run(20, 90))
    assert h.statuses["a"] == ["CLEAR"]


def test_a_raised_alert_freezes_when_collection_stops(history):
    h = history(alert("lookup", "lookup: average -10s unaligned of value", "every: 5s", "warn: $this > 80") +
                alert("calc", "calc: $value", "every: 5s", "warn: $this > 80"),
                run(20, 90), run(600))
    assert h.statuses == {"lookup": ["WARNING"], "calc": ["WARNING"]}


def test_two_thresholds_are_forgotten_at_a_reload(history):
    rule = alert("a", "calc: $value", "every: 5s", "warn: $this > (($status >= $WARNING) ? (50) : (80))")
    assert history(rule, run(20, 90), run(20, 60)).statuses["a"] == ["WARNING"]
    assert history(rule, run(20, 90), run(20, 60), {"do": "reload"}, run(20, 60)).statuses["a"] == \
        ["WARNING", "REMOVED", "CLEAR"]


def test_a_failed_message_is_not_sent_again(history):
    h = history(alert("a", "calc: $value", "every: 5s", "warn: $this > 80", "exec: /bin/false"),
                run(20, 90), {"do": "reload"}, run(20, 90))
    assert [r["exit_code"] for r in h.saved["a"] if r["sent"]] == [1]
    assert h.outcomes["a"] == [("WARNING", "sent"), ("WARNING", "same as the last one sent")]


def test_removed_is_not_sent(history):
    h = history(alert("a", "calc: $value", "every: 5s", "warn: $this > 80"),
                run(20, 90), {"do": "obsolete", "chart": "test.a"}, run(90))
    assert h.statuses["a"] == ["WARNING", "REMOVED"]
    assert h.sent["a"] == ["WARNING"]


def test_silence_is_decided_when_the_status_changes(history):
    silence, reset = {"do": "silence", "query": "cmd=SILENCE&alarm=a"}, {"do": "silence", "query": "cmd=RESET"}
    rule = alert("a", "calc: $value", "every: 5s", "delay: up 20s", "warn: $this > 80")
    # raised in silence: not sent after the silence either
    assert history(rule, run(20, 0), silence, run(40, 90), reset, run(100, 90)).outcomes["a"] == \
        [("WARNING", "silenced")]
    # raised before the silence, due during it: sent
    assert history(rule, run(20, 0), run(6, 90), silence, run(60, 90)).sent["a"] == ["WARNING"]


def test_silence_and_disable_share_one_switch(history):
    rules = alert("a", "calc: $value", "every: 5s", "warn: $this > 80") + \
        alert("b", "calc: $value", "every: 5s", "warn: $this > 80")
    # the second command turns the silence of 'a' into "do not evaluate"
    h = history(rules, run(20, 0), {"do": "silence", "query": "cmd=SILENCE&alarm=a"},
                {"do": "silence", "query": "cmd=DISABLE&alarm=b"}, run(20, 90))
    assert h.statuses == {"a": ["CLEAR"], "b": ["CLEAR"]}


def test_what_is_silenced_stays_so_after_a_restart(play, tmp_path):
    """The Agent keeps it in a file, and reads that at the start."""
    file = tmp_path / "silencers.json"
    file.write_text('{"all": false, "type": "SILENCE", "silencers": [{"alarm": "a"}]}')
    rules = "".join(alert(name, "calc: $value", "every: 5s", "warn: $this > 80") for name in "ab")
    trace = play([{"do": "start", "at": START}, chart(), run(20, 0), run(20, 90)], {"a.conf": rules},
                 conf=f"\n[health]\n    silencers file = {file}\n")
    assert [outcomes[-1] for outcomes in map(History(trace).outcomes.get, "ab")] == [("WARNING", "silenced"), ("WARNING", "sent")]


def test_a_change_during_a_delay_drops_the_waiting_message(history):
    h = history(alert("a", "calc: $value", "every: 5s", "delay: up 20s", "warn: $this > 80", "crit: $this > 95"),
                run(20, 0), run(60, 90), run(10, 100), run(60, 90))
    assert h.statuses["a"] == ["CLEAR", "WARNING", "CRITICAL", "WARNING"]
    assert h.sent["a"] == ["WARNING"]


def test_the_delay_up_applies_to_a_recovery_from_undefined(history):
    h = history(alert("a", "calc: $value", "every: 5s", "delay: up 30s down 7s", "warn: 10 / $this > 5"),
                run(20, 1), run(20, 0), run(60, 10), run(20, 1), run(20, 10))
    assert h.delays["a"]["UNDEFINED", "CLEAR"] == 30
    assert h.delays["a"]["WARNING", "CLEAR"] == 7


def test_and_and_or_bind_equally(history):
    h = history(alert("a", "calc: 1 or 0 and 0", "every: 5s") + alert("b", "calc: 1 or (0 and 0)", "every: 5s"), run(20, 1))
    assert set(h.values["a"]) == {0}
    assert set(h.values["b"]) == {1}


def test_every_before_lookup_is_lost(play):
    text = {"a.conf": alert("a", "every: 3s", "lookup: average -10s of value") +
            alert("b", "lookup: average -10s of value", "every: 3s")}
    configs = [r["text"] for r in scenario.records(play([{"do": "start"}], text), "config")]
    assert ['"update_every":10' in t for t in configs] == [True, False]


def test_an_alert_defined_later_is_seen_one_evaluation_late(history):
    h = history(alert("early", "calc: $source", "every: 5s") + alert("source", "calc: $value", "every: 5s") +
                alert("late", "calc: $source", "every: 5s"), run(21, 1), run(20, 2))
    changed = h.values["late"].index(2)
    assert h.values["early"][changed] == 1
    assert h.values["early"][changed + 1] == 2


def test_a_calc_that_uses_this_accumulates(history):
    h = history(alert("a", "calc: ($this == nan) ? (0) : ($this + $value)", "every: 5s"), run(26, 3))
    assert h.values["a"][:4] == [0, 3, 6, 9]


def test_infinity_has_no_sign(history):
    h = history(alert("minus", "calc: (0 - inf) == inf", "every: 5s") +
                alert("near", "calc: $value / 100000000 == 0", "every: 5s"), run(20, 5))
    assert set(h.values["minus"]) == {1}
    assert set(h.values["near"]) == {1}


def test_the_expression_in_a_message(history):
    """CLEAR shows the expression of the warning."""
    h = history(alert("a", "calc: $value", "every: 5s", "warn: $this > 80", "crit: $this > 95"),
                run(20, 0), run(20, 90), run(20, 100), run(20, 0))
    assert [m["expression"] for m in h.messages["a"]] == ["$this > 80", "$this > 95", "$this > 80"]


def test_a_delay_and_a_repeat_send_the_first_message_twice(history):
    def sent(repeat):
        return history(alert("a", "calc: $value", "every: 5s", "delay: up 20s", f"repeat: warning {repeat}",
                             "warn: $this > 80"), run(20, 0), run(26, 90)).sent["a"]

    assert sent("60s") == ["WARNING"]
    assert sent("10s") == ["WARNING", "WARNING"]  # both when the delay ends


@pytest.mark.parametrize("deleted, reminded", [(None, "ab"), ("test.b", "a")])
def test_no_reminder_of_an_alert_that_is_deleted_meanwhile(play, deleted, reminded):
    """Its chart goes while the script of the reminder before it runs."""
    rule = ("calc: $value", "every: 5s", "repeat: warning 30s", "warn: $this > 80")
    steps = [chart(), chart("test.b"), {"do": "run", "n": 10, "set": {id: {"value": 90} for id in ("test.a", "test.b")}},
             *([{"do": "free_when_told", "alert": "a", "chart": deleted}] if deleted else []), run(30, 90)]
    # the replay plays a pass as a whole
    trace = play([{"do": "start", "at": START}, *steps], {"a.conf": alert("a", *rule) + alert("b", *rule, on="test.b")}, replay=False)
    names = {r["a"]: r["name"] for r in scenario.records(trace, "entry") if "name" in r}
    entries = {r["e"]: names[r["a"]] for r in scenario.records(trace, "entry")}
    late = [entries[r["e"]] for r in list(scenario.records(trace, "message"))[2:]]
    assert "".join(late) == reminded


def test_a_repeating_alert_goes_on_after_its_chart_is_gone(history):
    h = history(alert("gone", "calc: $value", "every: 5s", "repeat: warning 30s", "warn: $this > 80") +
                alert("alive", "calc: $value", "every: 5s", "warn: $this > 80", on="test.b"),
                {"do": "run", "n": 20, "set": {"test.a": {"value": 90}, "test.b": {"value": 0}}},
                {"do": "obsolete", "chart": "test.a"}, run(600, 0, id="test.b"), charts=[chart(), chart("test.b")])
    assert "REMOVED" not in h.statuses["gone"]
    assert len(h.sent["gone"]) > 15


def test_a_silencer_by_template_silences_everything(history):
    h = history(alert("a", "calc: $value", "every: 5s", "warn: $this > 80"),
                run(20, 0), {"do": "silence", "query": "cmd=SILENCE&template=other"}, run(20, 90))
    assert h.outcomes["a"][1:] == [("WARNING", "silenced")]


def test_a_message_lists_as_many_alerts_as_fit(history):
    """The arguments of the command are limited: the list is cut, the count is not."""
    count = 400
    h = history("".join(alert(f"service_response_time_{n}", "calc: $value", "every: 5s", "warn: $this > 80")
                        for n in range(count)), run(20, 90))
    assert len(h.sent) == count
    message = h.messages["service_response_time_7"][0]
    assert message["warning_count"] == count - 1
    assert 8191 - 50 < len(message["warnings"]) < 8191
    assert message["warnings"].endswith(f"={START + 10}")


@pytest.mark.parametrize("size, fits", [(8190, True), (8191, False)])
def test_the_longest_list(history, size, fits):
    """The others are seven items of 1024 bytes with their commas, and the one that makes the list as long as `size`."""
    names = [f"n{n}{'x' * 1010}" for n in range(7)] + ["z" * (size - 7 * 1024 - 11), "own"]
    h = history("".join(alert(name, "calc: $value", "every: 5s", "warn: $this > 80") for name in names), run(20, 90))
    message = h.messages["own"][0]
    assert message["warning_count"] == 8
    assert len(message["warnings"]) == (size if fits else 7 * 1024 - 1)


def test_a_restart_sends_a_raised_alert_again(history):
    """The loading of the log adds REMOVED to each alert and copies "sent" from the event before: REMOVED was sent last."""
    rule = alert("a", "calc: $value", "every: 5s", "warn: $this > (($status >= $WARNING) ? (50) : (80))")
    assert history(rule, run(20, 0), run(20, 90), start={"save": True}).sent["a"] == ["WARNING"]
    h = history(rule, run(20, 90), start={"at": START + 100, "restart": True})
    assert h.outcomes["a"] == [("WARNING", "sent")]


def test_a_restart_forgets_the_status(history):
    rule = alert("a", "calc: $value", "every: 5s", "warn: $this > (($status >= $WARNING) ? (50) : (80))")
    history(rule, run(20, 0), run(20, 90), run(20, 60), start={"save": True})
    h = history(rule, run(20, 60), start={"at": START + 100, "restart": True})
    assert h.outcomes["a"] == [("CLEAR", "sent")]


def test_a_restart_sends_a_recovery_again(history):
    rule = alert("a", "calc: $value", "every: 5s", "warn: $this > 80")
    assert history(rule, run(20, 0), run(20, 90), run(20, 0), start={"save": True}).sent["a"] == ["WARNING", "CLEAR"]
    h = history(rule, run(20, 0), start={"at": START + 100, "restart": True, "save": True})
    assert h.outcomes["a"] == [("CLEAR", "sent")]
    h = history(rule, run(20, 0), start={"at": START + 200, "restart": True})
    assert h.outcomes["a"] == [("CLEAR", "sent")]


def test_a_restart_drops_a_message_that_waits(history):
    rule = alert("a", "calc: $value", "every: 5s", "delay: up 60s", "warn: $this > 80")
    h = history(rule, run(20, 0), run(20, 90), start={"save": True})
    assert h.statuses["a"] == ["CLEAR", "WARNING"]
    assert "a" not in h.sent
    h = history(rule, run(200, 0), start={"at": START + 60, "restart": True})
    assert h.outcomes["a"] == [("CLEAR", "clear, and nothing sent before")]


def test_a_delay_that_ends_at_the_moment_of_a_change(history):
    """The multiplier still counts: only after the delay it starts again."""
    h = history(alert("a", "calc: $value", "every: 1s", "delay: up 5s down 5s multiplier 2 max 1m", "warn: $this > 80", "crit: $this > 95"),
                run(15, 0), run(5, 90), run(30, 100))
    assert h.delays["a"]["CLEAR", "WARNING"] == 5 and h.delays["a"]["WARNING", "CRITICAL"] == 10


def test_a_lookup_that_begins_one_sample_after_the_last_one(history):
    h = history(alert("a", "lookup: average -10s unaligned of value", "every: 1s", "warn: $this > 80"), run(40, 90), run(25))
    assert h.statuses["a"][0] == "WARNING"


@pytest.mark.parametrize("length", (4094, 4095, 4096))
def test_a_line_as_long_as_the_buffer(play, length):
    """What comes after the longest line is not joined to it, in all builds: some versions of fgets() do that."""
    long = "alarm: a\non: test.a\nevery: 1s\nwarn: 1\ninfo: " + "x" * (length - 8) + "\\\\\n"
    trace = play([{"do": "start"}], {"a.conf": long + alert("b", "calc: $value", "every: 1s", "warn: $this > 5")})
    rules = [json.loads(r["text"])["name"] for r in scenario.records(trace, "config")]
    assert rules == (["a"] if length == 4094 else ["a", "b"])


@pytest.mark.parametrize("length, seen", [(10, 2), (1018, 1)])
def test_two_charts_and_a_name_that_is_too_long(play, length, seen):
    """The Agent cuts the key of an alert, so the second one is not made. The replay has no such keys."""
    steps = [{"do": "start"}, chart("test.a"), chart("test.b"),
             {"do": "run", "n": 10, "set": {"test.a": {"value": 1}, "test.b": {"value": 10}}}]
    rule = alert("x" * length, "calc: $value", "every: 1s", "warn: $this > 5", on="test.context", kind="template")
    trace = play(steps, {"a.conf": rule}, replay=length == 10)
    assert len({r["chart"] for r in scenario.records(trace, "entry") if "chart" in r}) == seen


def test_what_a_name_stands_for(play):
    """/api/v1/variable tells what a name would be in an alert of a chart, where it comes from, and among how many."""
    def ask(name, of="disk.a"):
        return {"do": "get", "path": "/api/v1/variable", "query": f"chart={of}&variable={name}"}

    disks = [{**chart(f"disk.{name}", dims=("used", "size"), device=name, kind="disk"), "context": "disk.space"} for name in "abc"]
    limits = [{**chart(f"limit.{name}", dims=("most",), device=name, kind="disk"), "context": "disk.limit"} for name in "cba"]
    values = {f"disk.{name}": {"used": number, "size": 100} for number, name in enumerate("abc", 1)}
    values |= {f"limit.{name}": {"most": number * 10} for number, name in enumerate("abc", 1)}
    trace = play([{"do": "start", "at": START}, *disks, *limits, {"do": "variable", "chart": "disk.a", "name": "speed", "value": 7},
                  {"do": "variable", "name": "cores", "value": 8}, {"do": "run", "n": 15, "set": values},
                  *map(ask, ("used", "size_raw", "used_last_collected_t", "speed", "cores", "double", "disk.limit.most", "limit.b.most", "now", "this", "status",
                             "WARNING", "last_collected_t", "nothing", "nothing.at.all")), ask("double", "limit.b"), ask("double", "none")],
                 {"a.conf": alert("double", "calc: $used * 2", "every: 1s", on="disk.space", kind="template")})
    answers = [r["answer"] for r in scenario.records(trace, "get")]
    assert "not found" in answers.pop()
    answers = [json.loads(answer) for answer in answers]
    assert [(a["variable"], a["instance"], a["context"]) for a in answers[:2]] == [("used", "disk.a", "disk.space"), ("size_raw", "disk.a", "disk.space")]
    found = [(a["value"], *a["source"].values()) if a["found"] else None for a in answers]
    here = "disk.a", "disk.space"
    last = START + 15
    assert found == [
        (1, "last stored value of dimension", *here, 1), (100, "last collected value of dimension", *here, 1), (last, "last collected time of dimension", *here, 1),
        (7, "chart variable", *here, 1), (8, "host variable", *here, 1), (2, "alarm value", *here, 3),
        (10, "last stored value of dimension", "limit.a", "disk.limit", 3), (20, "last stored value of dimension", "limit.b", "disk.limit", 1),
        (last, "current wall-time clock timestamp", *here, 1), (0, "current alert value", *here, 1), (0, "current alert status", *here, 1),
        (3, "warning status constant", *here, 1), (last, "current instance last_collected_t", *here, 1), None, None,
        (4, "alarm value", "disk.b", "disk.space", 3)]


@pytest.mark.parametrize("before", [
    # Cloud asks for all alerts, then the connection is lost before they are sent
    [{"do": "cloud", "what": "online"}, {"do": "cloud", "what": "stream"}, run(35, 0), {"do": "cloud", "what": "check", "versions": [1234]},
     {"do": "cloud", "what": "offline"}],
    # Cloud asks for them before it wants to hear of alerts at all
    [{"do": "cloud", "what": "online"}, {"do": "cloud", "what": "check", "versions": [1234]}, run(35, 0)],
], ids=["offline", "not streaming"])
def test_alerts_do_not_wait_for_cloud(history, before):
    text = alert("a", "calc: $value", "warn: $this > 10", "every: 5s")
    h = history(text, {"do": "cloud", "what": "know"}, *before, run(15, 0), run(60, 15), compare=False)
    assert h.statuses["a"][-2:] == ["CLEAR", "WARNING"] and h.sent["a"][-1] == "WARNING"


def test_a_variable_of_another_chart(history):
    """Such a name finds a dimension of another chart. A chart variable is only found if its own name is the whole text."""
    other = {"do": "chart", "id": "test.b", "context": "test.other", "dims": [{"id": "value"}]}
    values = {"do": "run", "n": 11, "set": {"test.a": {"value": 1}, "test.b": {"value": 1}}}
    text = alert("whole", "calc: ${test.other.size}", "every: 5s") + alert("short", "calc: ${test.other.limit}", "every: 5s")
    h = history(text, {"do": "variable", "chart": "test.b", "name": "test.other.size", "value": 42},
                {"do": "variable", "chart": "test.b", "name": "limit", "value": 21}, values, charts=[chart(), other])
    assert set(h.values["whole"]) == {42} and set(h.values["short"]) == {None}
