# SPDX-License-Identifier: GPL-3.0-or-later
"""The answers about alerts that come from the databases, or that only the MCP server gives: the history of alerts, the definitions behind it,
the log of a node, the tools.

As in test_readers.py an answer is the text that it is, and `outside/answers_*.txt` has it. Many rows are made with SQL, since no alert file leads
to them: two transitions of the same microsecond, columns without a value, texts of every length. They are of 2020, before the runs, so a question
can ask for them alone, and their times and ids are compared as they are.
"""

import hashlib
import itertools
import json
import random
import sqlite3
import uuid

import pytest

import outside
import scenario
from test_alert_rules import BY_NODE
from test_behaviors import alert
from test_log import SAVE, STEPS, connect, disconnect, free, stream_conf
from test_outside import LEVELS, chart, check_all, config, form, values
from test_readers import KEYS, MADE, NODES, OFTEN, agent_of, alarms, alerts, data, left, of_chart
from test_reference_readers import agents, get  # noqa: F401

WINDOW = "after=-864000"
OPTIONS = "minify", "long-keys", "rfc3339", "mcp", "debug", "config"
# the rules of alerts.d, for alerts with a chart and one without
RULES = f"""
groups:
  - name: rules
    interval: 2s
    rules:
      - {{alert: rule, expr: 'max by ({BY_NODE}, netdata_chart_id) (test_context{{netdata_dimension_name="value"}})', warning: {{above: 5}},
         critical: {{above: 50}}, unit: "%", labels: {{class: Errors, type: System, component: Disk}},
         annotations: {{summary: 'Value of {{{{ $labels.netdata_chart_id }}}}', description: 'It is {{{{ $value }}}}'}}}}
      - {{alert: of_all, expr: 'sum(test_context{{netdata_dimension_name="value"}})', critical: {{above: 500}}, notify: other}}
"""
SETTINGS = "    postpone alarms during hibernation for = 0\n"


def history(query=WINDOW, version=3):
    return get(f"/api/v{version}/alert_transitions", query)


def log(query="", node=None):
    return get(f"/host/{node}/api/v1/alarm_log" if node else "/api/v1/alarm_log", query)


def definition(id):
    return get("/api/v3/alert_config", f"config={id}")


def tool(name, **arguments):
    return {"do": "tool", "name": name, "arguments": arguments}


def read(root, database, query):
    with sqlite3.connect(f"file:{root / database}?mode=ro", uri=True) as db:
        return db.execute(query).fetchall()


def transitions_of(root):
    """The ids of the transitions of both kinds, the oldest first."""
    return ([str(uuid.UUID(bytes=id)) for id, in read(root, "state.db", "SELECT transition_id FROM health_log_detail d, health_log h WHERE "
                                                      "d.health_log_id = h.health_log_id AND h.kind IS NOT 1 ORDER BY d.unique_id")] +
            [id for id, in read(root, "cache/alerts.db", "SELECT uuid FROM transition ORDER BY id")])


def definitions_of(root):
    return ([str(uuid.UUID(bytes=id)) for id, in read(root, "state.db", "SELECT hash_id FROM alert_hash WHERE kind IS NOT 1 ORDER BY rowid")] +
            [id for id, in read(root, "cache/alerts.db", "SELECT uuid FROM definition ORDER BY uuid")])


# ----------------------------------------------------------------------------
# rows that no alert makes

MADE_AT = 1_600_000_000
OF_MADE = f"after={MADE_AT}&before={MADE_AT + 100}&last=1000"


class Sql(str):
    """What is SQL already, and no text."""


# the nodes, by the alert that each has: the driver gives the alerts of a node its own numbers
PARENT, CHILD = (Sql(f"(SELECT host_id FROM health_log WHERE alarm_id = {number})") for number in (1_000_000_000, 1_001_000_000))


def in_sql(value):
    if isinstance(value, Sql):
        return value
    if value is None:
        return "NULL"
    if isinstance(value, bytes):
        return f"X'{value.hex()}'"
    if isinstance(value, str):
        return value.isprintable() and value.isascii() and f"'{value.replace(chr(39), chr(39) * 2)}'" or \
            f"CAST(X'{value.encode('utf-8', 'surrogateescape').hex()}' AS TEXT)"
    return {"inf": "9e999", "-inf": "-9e999"}.get(str(value), str(value))


def sql(text, **more):
    return {"do": "database", "sql": text, **more}


def insert(table, columns):
    return sql(f"INSERT INTO {table} ({', '.join(columns)}) VALUES ({', '.join(map(in_sql, columns.values()))})")


def id_of(number):
    return f"{MADE}-0000-4000-8000-{number:012x}"


def bytes_of(number):
    return uuid.UUID(id_of(number)).bytes


def at(microseconds):
    return MADE_AT * 1_000_000 + microseconds


def made_definition(number, **columns):
    return insert("alert_hash", {"hash_id": bytes_of(number), "template": "test.made", "alarm": "made", "class": "Errors", "component": "Disk",
                                 "type": "System", "warn": "$this > 5", "units": "%", "p_update_every": 10, "source": "line=1,file=made.conf",
                                 **columns})


# health_log has these columns, and health_log_detail the others; `both` are in each
OF_ALERT = "host_id", "config_hash_id", "name", "chart", "chart_name", "family", "recipient", "units", "exec", "chart_context", "kind"


def made(number, time, **columns):
    """A transition of an alert of its own: the steps that make both rows. The time is in microseconds after MADE_AT."""
    unknown = set(columns) - {*OF_ALERT, *DETAIL}
    assert not unknown, unknown
    of_alert = {"health_log_id": 10_000 + number, "alarm_id": 5000 + number, "host_id": PARENT, "config_hash_id": bytes_of(0xc0),
                "name": f"made{number}", "chart": "test.made", "chart_name": "test.pretty", "family": "f", "recipient": "sysadmin", "units": "%",
                "exec": "./script", "chart_context": "test.made", **{name: value for name, value in columns.items() if name in OF_ALERT}}
    detail = {**DETAIL, "health_log_id": 10_000 + number, "unique_id": 2_000_000_000 + number, "alarm_id": 5000 + number,
              "transition_id": bytes_of(number), "global_id": at(time), **{name: value for name, value in columns.items() if name not in OF_ALERT}}
    return [insert("health_log", of_alert), insert("health_log_detail", detail)]


DETAIL = {"health_log_id": 0, "unique_id": 0, "alarm_id": 0, "alarm_event_id": 7, "updated_by_id": 0, "updates_id": 6, "when_key": MADE_AT,
          "duration": 30, "non_clear_duration": 20, "flags": 5, "exec_run_timestamp": MADE_AT + 1, "delay_up_to_timestamp": MADE_AT + 2,
          "info": "info", "exec_code": 0, "new_status": 3, "old_status": 1, "delay": 3, "new_value": 5.5, "old_value": 1, "last_repeat": 0,
          "transition_id": None, "global_id": 0, "summary": "summary"}


def made_by_rule(number, time, sent_ms=Sql("sent_ms"), exit_code=Sql("exit_code"), **changes):
    """A transition of alerts.d: a copy of the first one of the first rule, with other members of its record."""
    members = {"$.id": at(time), "$.uuid": id_of(number), "$.message.time_ms": at(time) // 1000, **changes}
    pairs = ", ".join(f"{in_sql(path)}, {in_sql(value)}" for path, value in members.items())
    return sql(f"INSERT INTO transition SELECT {members['$.id']}, '{id_of(number)}', alert, node, definition, json_set(record, {pairs}), "
               f"{in_sql(sent_ms)}, {in_sql(exit_code)} FROM transition WHERE json_extract(record, '$.message.from') = 'Clear' AND "
               "json_extract(record, '$.message.to') != 'Clear' ORDER BY id LIMIT 1", **{"in": "alerts.d"})


# ----------------------------------------------------------------------------
# the cases

ONE = alert("one", "calc: $value", *LEVELS, "units: %", "class: Errors", "type: System", "component: Disk", "info: I of ${label:device}",
            "summary: S of ${label:device}", on="test.context", kind="template")
TWO = alert("two", "lookup: max -10s at -2s unaligned absolute of value,!x", "calc: $this * 2", *LEVELS, "delay: up 1s down 2m multiplier 1.5 max 1h",
            "repeat: warning 1h critical 10s", "options: no-clear-notification", "exec: ./other", "to: a b", "host labels: role=*",
            "chart labels: device=!sdz *", on="test.a").replace("to: sysadmin\n", "")
PLAIN = alert("plain", "calc: $value", "every: 1s", "warn: $this > 5", on="test.b").replace("to: sysadmin\n", "")
CHARTS = [chart(labels={"device": "sda"}), chart("test.b", "test.other", name="pretty")]
CHILD_COMES = [connect(), chart(node="child", labels={"device": "nvme"})]


def forms(root):
    """The history of two nodes and both kinds of alerts with each option and each pair of them, and all other answers that have a form of their own.
    The child is away at first: the Agent does not know it, then it does, and then it is back."""
    stream_conf(root)
    first = [*CHARTS, *CHILD_COMES, values(10, a=10, b=3, child__a=3), values(12, a=100, b=10, child__a=1000), values(12, a=3, b=3, child__a=10)]
    pairs = [*itertools.combinations(OPTIONS, 1), *itertools.combinations(OPTIONS, 2)]
    logs = [log(), log("after=1000000004"), log("chart=test.b"), log("chart=pretty"), log("after=0x3b9aca04&chart=test.a"), log("after=none"),
            log("after=99999999999")]

    def by_id(root):
        some = transitions_of(root)
        ids = [*some[::9], some[-1]]
        return [*(history(f"options={options}&transition={id}") for id in ids for options in ("minify", "config,long-keys")),
                *(alerts(f"options={options}&transition={ids[0]}") for options in ("minify", "instances,minify", "values,minify", "summary,minify")),
                *(history(f"transition={id}") for id in ("none", str(uuid.UUID(int=0)), f"{ids[0].upper()}&nodes=none&last=1", f"{MADE}-0000")),
                *(definition(id) for id in definitions_of(root)), definition(definitions_of(root)[0].upper()), definition("none"),
                definition(str(uuid.UUID(int=0))), get("/api/v3/alert_config"), get("/api/v2/alert_config", "config=")]

    second = [*log_of_child(), {"do": "load_nodes"}, *log_of_child(), history(f"{WINDOW}&last=3&options=minify&nodes=child"), *CHARTS,
              values(3, a=3, b=3), history(f"{WINDOW}&last=100&options=minify"), *CHILD_COMES, values(3, a=3, b=3, child__a=3), *log_of_child(),
              *logs, history(f"{WINDOW}&last=4"), *(history(f"{WINDOW}&last=4&options={','.join(pair)}") for pair in pairs),
              history(f"{WINDOW}&last=4", 2), history(""), history("options=minify&last=100&after=-20&before=-10"), by_id]
    return [first, second], [ONE, TWO, PLAIN], SETTINGS, {"a.yaml": RULES}


def kinds(root):
    """Alerts of both kinds on two nodes, asked by status, name, context and node, while those of one kind only are raised on one node, and on none."""
    stream_conf(root)
    asked = [*(alerts(f"{KEYS},minify{more}") for more in (
        "", *(f"&status={status}" for status in ("clear", "warning", "critical", "raised", "active", "undefined", "uninitialized", "clear|critical", "CLEAR", "none")),
        "&alert=low", "&alert=one", "&alert=!low|*", "&nodes=child", "&nodes=child&status=raised", "&scope_nodes=child&status=clear", "&scope_contexts=test.other",
        "&scope_contexts=test.context&status=raised", "&contexts=test.other", "&alert=low&status=clear")), *alarms(), *NODES]
    begin = [chart(module="mod"), chart("test.b", "test.other"), *CHILD_COMES]
    low = RULES.replace("above: 5}", "above: 2}").replace("alert: rule", "alert: low")
    return [[*begin, values(4, a=10, b=10, child__a=30), *asked, values(4, a=30, b=100, child__a=10), *asked, values(4, a=1000, b=10, child__a=100), *asked,
             disconnect(), values(3, a=10, b=10), *asked]], [ONE, PLAIN], SETTINGS, {"a.yaml": low}


def gaps(root):
    """Alerts without a unit, a recipient or a value, for the answers of version 1 and the others that show alerts of a chart, and the words of version 1."""
    rules = [alert("no_unit", "calc: $value", *LEVELS[:2], on="test.a").replace("to: sysadmin\n", ""), alert("infinite", "calc: $value / 0", *LEVELS),
             alert("nan", "calc: $nothing", *LEVELS), alert("all", "lookup: average -3s unaligned", *LEVELS)]
    page = json.dumps(form("page"))
    steps = [chart(units=""), config("add", "page", page), values(5, a=100), *alarms(), alerts(), log(), history(f"{WINDOW}&last=100"),
             *(get("/api/v1/alarms_values", words) for words in ("all&active", "active&all", "all=true", "active=true", "all=false", "ALL", "&&all")),
             *(one for name in ("no_unit", "NO_UNIT", "infinite", "nan", "all", "page") for one in of_chart("test.a", name)), data()]
    return [steps], rules


def log_of_child():
    return [log(node="child"), log("after=1", "child")]


WITH_ROWS = [chart(), connect(), chart(node="child"), values(4, a=100, child__a=100)]


def odd_rows(root):
    """Rows that an older Agent, a damaged disk or a hand can have left: columns without a value, with an empty one or with one of another kind;
    texts as long as what the answer has room for, and longer; ids and numbers at their ends."""
    stream_conf(root)
    texts = "name", "chart", "chart_name", "family", "recipient", "units", "exec", "chart_context", "info", "summary"
    rows = [{}]
    rows += [{name: value} for name in texts for value in (None, "", b"blob\xff", 17)]
    rows += [{name: value} for name in DETAIL if name not in ("health_log_id", "unique_id", "global_id", "alarm_id", *texts)
             for value in (None, "", "12abc", 2.7, -1)]
    lengths = {"name": 47, "family": 47, "units": 47, "chart_context": 95, "recipient": 95, "exec": 511, "info": 511, "summary": 511, "chart": 1199,
               "chart_name": 1199}
    # the last one has a letter of two bytes across the end
    rows += [{name: text} for name, most in lengths.items() for text in ("x" * most, "x" * most + "y", "x" * (most - 1) + "é", "x" * (most - 2) + "é")]
    rows += [{"name": text, "info": text, "chart_name": text, "chart_context": text, "recipient": text}
             for text in ("bad\udcffbyte", "zero\0byte", 'q"\\\n\t\r\b\f\x01\x1f\x7f', "größe €", " blank ", "a,b|c")]
    rows += [{"exec_code": 2**31}, {"flags": 2**32 - 1}, {"flags": 2**63 - 1}, {"new_status": 4}, {"new_status": -2, "old_status": 4}, {"new_status": 99},
             {"new_status": 2, "old_status": 2}, {"new_status": 0, "old_status": 3}, {"new_value": float("inf"), "old_value": float("-inf")},
             {"new_value": 1e300, "old_value": -1.23456789e-7}, {"new_value": 2**53 + 1, "old_value": 0.1}, {"when_key": 2**40, "delay": 2**33},
             {"when_key": 100, "exec_run_timestamp": 0}, {"kind": 0}, {"kind": 2}]
    rows += [{column: value} for column in ("transition_id", "config_hash_id") for value in (None, b"", bytes(15), bytes(16), bytes(17), "x" * 16)]
    rows += [{"config_hash_id": bytes_of(number)} for number in range(0xc1, 0xc9)]
    definitions = [made_definition(0xc0), made_definition(0xc1, **{"class": None, "type": None, "component": None, "source": None}),
                   made_definition(0xc2, **{"class": "", "type": "", "component": "", "source": ""}),
                   made_definition(0xc3, **{"class": "c" * 48, "type": "t" * 46 + "é", "component": "p" * 47, "source": "none"}),
                   made_definition(0xc4, kind=1), made_definition(0xc5, kind=2), made_definition(0xc6, **{"class": b"\xff", "type": 5, "component": "a\0b"}),
                   insert("alert_hash", {"hash_id": bytes(16), "class": "of zeros"})]
    # the definition of 0xc7 and 0xc8 is gone
    steps = [*WITH_ROWS, *definitions, *(step for number, row in enumerate(rows, 1) for step in made(number, number * 10, **row))]
    # a transition of a node that is none, and the same one of a node
    steps += [*made(990, 0, host_id=bytes(15)), *made(991, 0, transition_id=bytes_of(990))]
    ends = [2**53 - 1, 2**53, 2**53 + 1, 2**63 - 1]
    steps += [step for number, id in enumerate(ends, 1000) for step in made(number, 0, global_id=id, name=f"at_{id}")]
    # the clock of the run ends the window, unless both ends are before it
    asked = [history(f"{OF_MADE}&options={options}") for options in ("minify", "minify,mcp,rfc3339")]
    asked += [history(f"transition={id_of(number)}&options=minify") for number in (990, *range(1000, 1004))]
    asked += [log(f"after={1_999_999_999}"), log("chart=17"), log(f"after={2_000_000_100}&chart=test.made")]
    return [[*steps, *asked]], [ONE], "    in memory max health log entries = 1000\n"


def odd_ids(root):
    """Rules whose ids are no ids, and alerts of them. And one with the class that a filter has for a rule without one."""
    wrong = b"", bytes(15), bytes(17), "x" * 17
    rows = [step for number, id in enumerate(wrong, 1) for step in (insert("alert_hash", {"hash_id": id, "class": "wrong"}), *made(number, number, config_hash_id=id))]
    asked = [log(), *(history(f"{OF_MADE}&options={options}") for options in ("minify", "minify,config")), history(f"transition={id_of(1)}&options=minify")]
    for number, name in ((0xc0, "Errors"), (0xc1, "unknown"), (0xc2, None)):
        rows += [made_definition(number, **{"class": name}), *made(number, number, config_hash_id=bytes_of(number))]
    return [[*WITH_ROWS, *rows, *asked]], [ONE]


def timezones(root):
    """The log of a node whose timezone changes."""
    zones = ("America/St_Johns", "NST", -12600), ("Asia/Kathmandu", "+0545", 20700)
    asked = [one for name, short, offset in zones for one in ({"do": "timezone", "name": name, "short": short, "offset": offset}, log())]
    return [[chart(), values(3, a=1000), *asked]], [ONE]


def copies(root):
    """The tables of the alerts of health.d also have alerts of alerts.d, for Netdata Cloud. A build without alerts.d would show them."""
    asked = [log(), log("chart=test.made"), history(f"{OF_MADE}&options=minify"), history(f"transition={id_of(1)}&options=minify")]
    return [[*WITH_ROWS, made_definition(0xc0), *made(1, 1, kind=1), *made(2, 2), *asked]], [ONE]


def odd_rows_of_rules(root):
    """The same for the log of alerts.d."""
    stream_conf(root)
    about = "$.place.context", "$.place.chart", "$.place.chart_name", "$.message.unit", "$.message.notify"
    changes = [{}, *({name: value} for name in about for value in ("", None, "x" * 96, "x" * 46 + "é", 'q"\\\n<b>')),
               {"$.place.node": "none"}, {"$.place.node": ""}, {"$.place.node": str(uuid.UUID(int=5))}, {"$.origin.definition": id_of(0xee)},
               {"$.message.labels": Sql("json('[]')")}, {"$.message.labels": Sql("""json('[["alertname",""],["class",""]]')""")},
               {"$.message.labels": Sql(f"""json('[["alertname","{'n' * 60}"],["class","{'c' * 60}"],["type","{'t' * 47}"],["component","{'p' * 48}"]]')""")},
               {"$.message.annotations": Sql("json('[]')")}, {"$.message.annotations": Sql(f"""json('[["summary","{'s' * 600}"],["description","{'d' * 600}"]]')""")},
               *({"$.message.value": first, "$.old_value": second} for first, second in (
                   (None, None), ("inf", "-inf"), ("NaN", "1e300"), ("9007199254740993", "-0.0000001"), ("0.1", "0"))),
               *({"$.message.reason": reason, "$.message.to": to} for reason in ("NoData", "RuleChanged", "Limit", "Removed", "Value") for to in ("Clear", "Critical")),
               {"$.message.reason": "none"}, {"$.duration_ms": 1999, "$.raised_for_ms": 2**45}, {"$.duration_ms": -1500}, {"$.message.alert": 0},
               {"$.message.is_sent": Sql("json('false')")}, {"$.message.raised_ms": None}, {"$.message.from": "Critical", "$.message.to": "Clear"},
               # a beginning is not in the list
               {"$.message.to": "Clear"}]
    rows = [made_by_rule(number, number * 10, **more) for number, more in enumerate(changes, 1)]
    rows += [made_by_rule(500 + number, 5000 + number, sent, code) for number, (sent, code) in enumerate(
        [(None, None), (None, 1), (1999, None), (0, 0), (2**45, 127), (1000, -1), (1000, 2**31), (1000, 2**40), ("text", 0), (1000, "text")])]
    ends = [2**53 - 1, 2**53, 2**53 + 1, 2**62]
    rows += [made_by_rule(600 + number, 0, **{"$.id": id}) for number, id in enumerate(ends)]
    rows += [sql(f"INSERT INTO transition VALUES ({at(9000 + number)}, '{id_of(700 + number)}', 1, '', '', {record}, 0, 0)", **{"in": "alerts.d"})
             for number, record in enumerate(("'{}'", "''", "'none'", "X'ff'", "5"))]
    # the copy for Netdata Cloud of an alert of alerts.d, which only a build without alerts.d shows as its own
    rows += made(800, 0, kind=1)
    asked = [history(f"{OF_MADE}&options={options}") for options in ("minify", "minify,mcp,rfc3339", "minify,config,debug")]
    asked += [one for number in (1, 2, len(changes), 500, 600, 601, 602, 603, 700, 701, 704, 800) for one in (
        history(f"transition={id_of(number)}&options=minify"), alerts(f"transition={id_of(number)}&options=minify,summary"))]
    # the other conditions do not count for one that is named
    asked += [history(f"transition={id_of(1)}&options=minify&{more}") for more in ("nodes=none", "nodes=!*", "alert=none", "contexts=none", OF_MADE)]
    return [[*WITH_ROWS, *rows, *asked]], [ONE], SETTINGS, {"a.yaml": RULES}


def same_time(root):
    """Transitions of the same microsecond: of two nodes, of one, and of both kinds of alerts. The page ends among them."""
    stream_conf(root)
    rows = [made_definition(0xc0)]
    for number, (time, node) in enumerate([(5, PARENT), (5, CHILD), (5, PARENT), (6, CHILD), (6, PARENT), (4, PARENT), (4, CHILD)], 1):
        rows += made(number, time, host_id=node)
    rows += [made_by_rule(100 + time, time, **{"$.place.chart": f"rule{time}"}) for time in (4, 5, 7)]
    asked = [history(f"{OF_MADE}&last={last}&options=minify") for last in range(1, 12)]
    asked += [history(f"{OF_MADE}&anchor_gi={at(time)}&last={last}&options=minify") for time in (4, 5, 6) for last in (1, 2, 20)]
    return [[*WITH_ROWS, *rows, *asked]], [ONE], SETTINGS, {"a.yaml": RULES}


def same_id(root):
    """A transition of each kind with the same id, one of an alert whose number has more bits than C looked at, and one whose rule is not known."""
    def renamed(alert, number, alarm_id):
        return sql(f"UPDATE health_log_detail SET transition_id = {in_sql(bytes_of(number))}, alarm_id = {alarm_id} WHERE unique_id = (SELECT max(d.unique_id) "
                   f"FROM health_log_detail d, health_log h WHERE d.health_log_id = h.health_log_id AND h.name = '{alert}')")

    asked = [one for number in (1, 2, 3) for one in (history(f"transition={id_of(number)}&options=minify"),
                                                  alerts(f"transition={id_of(number)}&options=minify,summary"))]
    asked += [history(f"transition=none&{OF_MADE}&options=minify")]
    return [[*WITH_ROWS, renamed("one", 1, "alarm_id"), renamed("other", 2, "alarm_id + 4294967296"), renamed("gone", 3, "alarm_id"),
             sql("DELETE FROM alert_hash WHERE alarm = 'gone'"), made_by_rule(1, 1), *asked]], \
        [ONE, alert("other", "calc: $value", *LEVELS), alert("gone", "calc: $value", *LEVELS)], SETTINGS, {"a.yaml": RULES}


def pages(root):
    """How many transitions are given, from where on, and of which time: each number right at an id, one before it and one after it."""
    rows = [made_definition(0xc0)]
    second = 1_000_000
    times = [0, 1, second - 1, second, second + 1, 2 * second - 1, 2 * second, 2 * second + 1, 3 * second]
    for number, time in enumerate(times, 1):
        rows += made(number, time)
    rows += [made_by_rule(100 + number, time) for number, time in enumerate((0, second, 2 * second, 3 * second))]
    n = len(times) + 4
    lasts = [0, 1, 2, n - 1, n, n + 1, 4294967295, 4294967296, 4294967297, -1, "0x3", "010", "3x", "x", " 2", 1e3, ""]
    anchors = [at(time) + more for time in (0, second, 3 * second) for more in (-1, 0, 1)] + [0, 2**63, 2**64 - 1, 2**64, -1, "x", "12x"]
    windows = [(0, 1), (0, 0), (1, 2), (1, 3), (2, 1), (3, 100), (4, 100), (-10, 0), (-10, -1)]
    asked = [history(f"after={MADE_AT}&before={MADE_AT + 100}&options=minify&last={last}") for last in lasts]
    asked += [history(f"{OF_MADE}&last={last}&anchor_gi={anchor}&options=minify") for anchor in anchors for last in (2, 100)]
    asked += [history(f"after={MADE_AT + after}&before={MADE_AT + before}&last=100&options=minify") for after, before in windows]
    asked += [history(f"{more}&last=100&options=minify") for more in (f"after={MADE_AT}", f"before={MADE_AT + 1}", "after=0&before=0",
                                                                        "after=x", f"after={MADE_AT}&before=x")]
    return [[*WITH_ROWS, *rows, *asked]], [ONE], SETTINGS, {"a.yaml": RULES}


def facets(root):
    """What each filter leaves, and how often each value is counted. A value stays in the list when it is counted no more."""
    stream_conf(root)
    rows = [made_definition(0xd0), made_definition(0xd1, **{"class": "Latency", "type": "Web Server", "component": "Nginx"}),
            made_definition(0xd2, **{"class": "", "type": None, "component": "disk"}),
            made_definition(0xd3, **{"class": "errors", "type": "a|b", "component": "a b"})]
    # its definition is gone: nobody sees it, not even in a filter
    rows += made(50, 50, config_hash_id=bytes_of(0xdf), name="undefined", recipient="nobody")
    seen = [
        {"name": "one", "config_hash_id": bytes_of(0xd0)}, {"name": "two", "config_hash_id": bytes_of(0xd1), "new_status": 4},
        {"name": "one", "config_hash_id": bytes_of(0xd2), "host_id": CHILD, "recipient": None}, {"name": "One", "config_hash_id": bytes_of(0xd3)},
        {"name": "three", "config_hash_id": bytes_of(0xd1), "host_id": CHILD, "recipient": "", "new_status": 1, "old_status": 3},
        {"name": "two", "config_hash_id": bytes_of(0xd0), "chart": "test.x", "chart_name": None, "new_status": -1, "old_status": 4},
        {"name": "four", "config_hash_id": bytes_of(0xd0), "chart_context": "Test.Made", "chart_name": "test.Other", "recipient": "SysAdmin"},
        {"name": "x" * 60, "config_hash_id": bytes_of(0xd1), "new_status": -2, "old_status": 3, "recipient": "r" * 100, "chart_context": "c" * 100},
        # not raised before nor after
        {"name": "calm", "config_hash_id": bytes_of(0xd1), "new_status": 1, "old_status": 0},
        {"name": "calm", "config_hash_id": bytes_of(0xd1), "new_status": 2, "old_status": 2},
    ]
    for number, columns in enumerate(seen, 1):
        rows += made(number, number, **{"config_hash_id": bytes_of(0xd0), **columns})
    rows += [made_by_rule(100, 20), made_by_rule(101, 21, **{"$.place.context": "test.made", "$.message.to": "Critical", "$.message.notify": "dba"})]
    filters = ["f_status=WARNING", "f_status=warning,critical", "f_status=CLEAR", "f_status=RAISED", "f_status=REMOVED|UNDEFINED", "f_type=System",
               "f_type=Web Server", "f_type=web*", "f_type=unknown", "f_type=a|b", "f_type=!System|*", "f_role=root", "f_role=ROOT", "f_role=sysadmin",
               "f_role=" + "r" * 100, "f_role=" + "r" * 95, "f_role=nobody", "f_class=Errors", "f_class=unknown", "f_class=!*", "f_class=",
               "f_component=disk", "f_component=a b", "f_component=!disk", "f_component=*s*,Nginx", "f_node=child", "f_node=none", "f_node=*",
               "f_alert=one", "f_alert=o*", "f_alert=*e", "f_alert=" + "x" * 60, "f_alert=" + "x" * 47, "f_alert=one,two", "f_instance=unknown",
               "f_instance=test.pretty", "f_instance=test.x", "f_instance=*OTHER", "f_context=test.made", "f_context=" + "c" * 100, "f_context=!test.made *",
               # two that each leave another row, and two that both exclude one
               "f_status=CRITICAL&f_class=Errors", "f_alert=one&f_class=Latency", "f_alert=one&f_role=sysadmin", "f_type=Web Server&f_component=Disk",
               "f_status=WARNING&f_alert=two&f_class=Latency", "f_alert=none&f_class=none", "f_alert=none&f_class=none&f_type=none",
               "f_status=WARNING&f_status=CRITICAL", "alert=one", "alert=o*", "alert=One", "alert=none", "context=test.made", "contexts=test.made",
               "contexts=test.*", "contexts=Test.Made", "contexts=test.context", "context=test.context&contexts=test.made", "scope_contexts=test.context",
               "scope_contexts=test.made", "alert=one&f_alert=two", "alert=one&context=test.made&f_status=WARNING", "nodes=child", "nodes=!child|*",
               "nodes=none", "scope_nodes=child", "scope_nodes=unittest&nodes=child", "nodes=child&f_class=Errors", "cardinality_limit=1"]
    asked = [history(f"{OF_MADE}&last=100&options=minify{more}{one}") for one in ["", *filters] for more in ("&",)]
    asked += [history(f"{OF_MADE}&last=2&options=minify&{one}") for one in filters[:4]]
    # in the summary of the nodes the GUID of a node that is gone is its name
    gone = [history(f"{OF_MADE}&last=100{more}") for more in ("", "&options=minify,mcp,rfc3339", "&options=long-keys&f_status=CRITICAL")]

    def of_node(root):
        ids = [str(uuid.UUID(bytes=id)) for id, in read(root, "state.db", "SELECT DISTINCT host_id FROM health_log ORDER BY alarm_id DESC")]
        return [history(f"{OF_MADE}&options=minify&f_node={node}") for node in ids]

    begin = [*WITH_ROWS, {"do": "cloud", "what": "know"}, *rows]
    return [[*begin, *asked, *gone], [chart(), values(3, a=10), of_node, *gone, {"do": "load_nodes"}, *gone,
             # the child is here, and health did not see it yet
             *CHILD_COMES, *gone, values(3, a=10, child__a=10), of_node, *gone]], \
        [ONE], SETTINGS, {"a.yaml": RULES}


def broken(root):
    """The tables of `health.d` do not answer, all of them or one: what is asked of them fails or is empty, and the rest is there."""
    def ids(root):
        (one, *_, other), (config, *_, rule) = transitions_of(root), definitions_of(root)
        asked = [log(), log("after=1"), *(history(f"{WINDOW}{more}&options=minify,config") for more in ("", "&nodes=none")),
                 *(history(f"transition={id}&options=minify") for id in (one, other)), *(definition(id) for id in (config, rule, id_of(1))),
                 *(alerts(f"transition={id}&options=minify,summary") for id in (one, other)), tool("list_alert_transitions"), *alarms()]
        tables = "alert_hash", "health_log_detail", "health_log"
        return [*asked, *itertools.chain(*([sql(f"ALTER TABLE {table} RENAME TO away"), *asked, sql(f"ALTER TABLE away RENAME TO {table}")]
                                            for table in tables)), *asked]

    begin = [chart(), *CHILD_COMES, values(4, a=100, child__a=1000)]
    return [begin, [*begin, ids]], [ONE], SETTINGS, {"a.yaml": RULES}


def node_goes(root):
    """The history of a node whose charts are gone, of one that is archived, and of one that is removed."""
    stream_conf(root)
    asked = [history(f"{WINDOW}&last=100&options=minify"), history(f"{WINDOW}&last=100&options=minify&nodes=child"), alarms("child")[0],
             log(node="child"), *(alerts(f"options=instances,summary,minify{more}") for more in ("", "&nodes=child"))]

    def of_child(root):
        ids = [str(uuid.UUID(bytes=id)) for id, in read(root, "state.db", "SELECT transition_id FROM health_log_detail d, health_log h WHERE "
                                                        "d.health_log_id = h.health_log_id AND h.alarm_id >= 1001000000 ORDER BY d.unique_id")]
        return [one for id in ids for one in (history(f"options=minify&transition={id}"), alerts(f"options=summary,minify&transition={id}"))]

    first = [chart(), *CHILD_COMES, values(4, a=100, child__a=100), values(4, a=3, child__a=3), SAVE, *asked, free("child:test.a"),
             values(3, a=3), SAVE, *asked, disconnect(), values(3, a=3), SAVE, *asked]
    second = [chart(), values(3, a=3), SAVE, of_child, *asked, {"do": "load_nodes"}, *asked, of_child]
    third = [chart(), *CHILD_COMES, values(3, a=3, child__a=3), SAVE, disconnect(), values(1, a=3), SAVE,
             {"do": "remove_node", "node": "child"}, values(3, a=3), SAVE, *asked, of_child]
    return [first, second, third], [ONE, TWO], "[db]\n    cleanup orphan hosts after = 1m\n"


COLUMNS = ("alarm", "template", "on_key", "class", "component", "type", "lookup", "every", "units", "calc", "families", "green", "red", "warn", "crit",
           "exec", "to_key", "info", "delay", "options", "repeat", "host_labels", "p_db_lookup_dimensions", "p_db_lookup_method", "p_db_lookup_options",
           "p_db_lookup_after", "p_db_lookup_before", "p_update_every", "source", "chart_labels", "summary", "time_group_condition",
           "time_group_value", "time_group_options", "dims_group", "data_source", "kind")


def definitions(root):
    """A definition without a value in one column after the other, with an empty one, and with values that no Agent writes; all columns at once.
    Then the order of the definitions of a history: they are stored in another one than the alerts are."""
    full = {"p_db_lookup_after": -60, "p_db_lookup_before": -5, "p_db_lookup_options": 0x42, "on_key": "test.key", "calc": "$this", "crit": "$this > 9",
            "to_key": "dba", "green": "5", "red": "1e3", "time_group_value": 1.5, "p_db_lookup_dimensions": "a,b", "p_db_lookup_method": "average"}
    kinds = [full, *({**full, column: value} for column in COLUMNS for value in (None, "")), dict.fromkeys(COLUMNS), dict.fromkeys(COLUMNS, ""),
             {column: "t\"\\\udcff\n" + column for column in COLUMNS if column != "kind"}, {column: 7 for column in COLUMNS}]
    kinds += [{**full, **more} for more in (
        {"p_db_lookup_options": -1}, {"p_db_lookup_options": 2**31}, {"p_db_lookup_after": 2**31}, {"p_db_lookup_after": 2**33 + 5},
        {"p_db_lookup_after": 0}, {"p_db_lookup_after": MADE_AT, "p_db_lookup_before": MADE_AT + 60}, {"p_update_every": -1}, {"p_update_every": 2**31},
        {"dims_group": 99, "data_source": 99, "time_group_condition": 99}, {"dims_group": -1, "data_source": -1, "time_group_condition": -1},
        *({"dims_group": n, "data_source": n, "time_group_condition": n} for n in range(1, 8)), {"green": "nan", "red": "inf"}, {"green": "x", "red": " 5 "},
        {"time_group_value": float("inf")}, {"time_group_value": -0.0}, {"time_group_value": "text"}, {"time_group_options": ">10"}, {"warn": None, "crit": None},
        {"info": "i" * 3000}, {"template": "t\0t"})]
    steps = [*WITH_ROWS[:1], values(3, a=100), *(made_definition(0x100 + number, **columns) for number, columns in enumerate(kinds))]
    steps += [definition(id_of(0x100 + number)) for number in range(len(kinds))]
    for number, config in enumerate((3, 1, 4, 0, 2, 1, 3)):
        steps += [*made(number + 1, number, config_hash_id=bytes_of(0x300 + config))]
    steps += [made_definition(0x300 + number, alarm=f"definition{number}") for number in (2, 0, 4, 1, 3)]
    steps += [made_by_rule(100, 3)]
    of_rule = [{}, {"name": ""}, {"name": "n" * 1000}, {"context": ""}, {"expr": "a <b and c < d and <e"}, {"unit": ""}, {"every_ms": 1500}, {"every_ms": 0},
               {"every_ms": 2**45}, {"levels": [None, None]}, {"levels": ["above: 1", None]}, {"levels": ["<script", "x <y"]}, {"notify": ""},
               {"notify_clear": False}, {"labels": []}, {"labels": [["class", ""], ["type", "t"], ["other", "o"]]}, {"annotations": []},
               {"annotations": [["summary", 'q"\\\n'], ["description", "größe"], ["link", "x"]]}, {"labels": None}]
    base = {"name": "rule", "context": "test.context", "expr": "up", "unit": "%", "every_ms": 2000, "levels": ["above: 5", "above: 50"], "notify": "root",
            "notify_clear": True, "labels": [["class", "Errors"]], "annotations": [["description", "It is {{ $value }}"]]}
    records = [json.dumps({**base, **more}, ensure_ascii=False) for more in of_rule] + ["", "{}"]
    for number, record in enumerate(records, 0x400):
        steps += [sql(f"INSERT INTO definition VALUES ('{id_of(number)}', {in_sql(record)})", **{"in": "alerts.d"}), definition(id_of(number))]
    steps += [made_by_rule(number, 60_000_000 + number, **{"$.origin.definition": id_of(number)}) for number in range(0x400, 0x400 + len(records))]
    # one that both have is that of health.d
    steps += [sql(f"INSERT INTO definition VALUES ('{id_of(0x100)}', {in_sql(records[0])})", **{"in": "alerts.d"}), definition(id_of(0x100))]
    # each with all its members, in the history
    for number, _ in enumerate(kinds):
        steps += made(1000 + number, 50_000_000 + number, config_hash_id=bytes_of(0x100 + number))
    steps += [history(f"after={MADE_AT}&before={MADE_AT + 10}&last={last}&options=minify,config{more}") for last in (3, 100) for more in ("", ",mcp,rfc3339")]
    steps += [history(f"after={MADE_AT + 40}&before={MADE_AT + 70}&last=500&options=config,{more}") for more in ("minify,debug,long-keys", "minify,mcp,rfc3339")]
    return [steps], [ONE], SETTINGS, {"a.yaml": RULES}


def names(root):
    """What the lists of an alert collect: recipients of several words, letters that a label cannot have, texts that are too long for one, no text at
    all; two alerts with one name on a chart; and an alert that a transition finds, with each option."""
    stream_conf(root)

    def of(name, text, on="test.context", *more):
        fields = [f"{key}: {text}" for key in ("class", "type", "component")] if text else []
        return alert(name, "calc: $value", *LEVELS, *fields, *more, on=on, kind="template").replace("sysadmin", text or "")

    texts = ("a b  c", "tab\tand,comma|bar", "größe \udcff", "x" * 250, "semi;colon:slash/back\\", '"quoted" \'text\'', " @#$%^&*()=+[]{}<>?!~`", "")
    rules = [of(f"n{number % 4}", text, more) for number, (text, more) in enumerate(itertools.product(texts, ("test.context", "test.other")))]
    rules += [alert("twice", "calc: $value", *LEVELS), alert("twice", "calc: $value * 2", *LEVELS, on="test.context", kind="template"),
              of("silent_one", "silent")]
    ends = alert("ends", "calc: $value", *LEVELS, "summary: it ends")
    both = [chart(labels={"device": "sda", "_collect_module": "m o\"d"}, module="mod"), chart("test.b", "test.other", module="other"),
            *CHILD_COMES]
    options = ("", "summary", "instances", "values", "summary,instances,values", "mcp", "mcp,summary", "mcp,instances", "mcp,values", "long-keys",
               "minify", "rfc3339", "debug", "config", "summary,instances,values,debug,rfc3339,long-keys")

    def by_transition(root):
        # the last one of an alert that is still there, and the only ones of one that is not
        ids = [read(root, "state.db", "SELECT hex(transition_id) FROM health_log_detail d, health_log h WHERE d.health_log_id = h.health_log_id AND "
                                      f"h.name = '{name}' ORDER BY d.unique_id DESC LIMIT 1")[0][0] for name in ("twice", "ends")]
        ids = [str(uuid.UUID(id)) for id in ids]
        return [*(alerts(f"options={one}&transition={ids[0]}") for one in options), alerts(f"{KEYS}&transition={ids[1]}"),
                *(alerts(f"{KEYS},minify&transition={ids[0]}{more}") for more in ("&nodes=none", "&alert=none", "&alert=twice", "&status=clear",
                                                                                  "&status=raised", "&scope_contexts=none")),
                *(alerts(f"options=summary,minify&transition={id}") for id in ("none", str(uuid.UUID(int=0))))]

    begin = [*both, values(4, a=100, b=10, child__a=3)]
    return [[{"do": "file", "name": "ends.conf", "text": ends}, {"do": "reload"}, *begin, *alarms(), alerts(), alerts(KEYS + ",mcp"), *(alerts(f"options=minify,{one}") for one in options)],
            [{"do": "file", "name": "ends.conf"}, {"do": "reload"}, *begin, by_transition]], rules


def tools(root):
    """The tools of the MCP server, with each limit around what there is, wrong arguments, and nothing to show."""
    stream_conf(root)
    raised, all_alerts, transitions = "list_raised_alerts", "list_running_alerts", "list_alert_transitions"
    every = {"status": ["CRITICAL", "WARNING", "CLEAR", "UNDEFINED", "UNINITIALIZED", "REMOVED"]}
    begin = [chart(labels={"device": "sda"}), chart("test.b", "test.other"), *CHILD_COMES, tool(raised), tool(all_alerts), tool(transitions, **every),
             values(10, a=10, b=3, child__a=3), values(10, a=100, b=10, child__a=1000),
             *(tool(raised, **more) for more in ({}, *({"cardinality_limit": limit} for limit in range(1, 9)))), values(10, a=3, b=3, child__a=10)]
    asked = [tool(name, cardinality_limit=limit) for name in (raised, all_alerts) for limit in range(1, 7)]
    asked += [tool(name, **more) for name in (raised, all_alerts) for more in (
        {}, {"nodes": ["child"]}, {"nodes": ["none"]}, {"nodes": "child"}, {"nodes": []}, {"metrics": ["test.other"]}, {"metrics": ["test.other", "test.context"]},
        {"metrics": ["none"]}, {"metrics": ["test.*"]}, {"alerts": "one"}, {"alerts": "one|r*"}, {"alerts": ""}, {"alerts": ["one"]}, {"after": -5}, {"after": -5, "before": -3},
        {"cardinality_limit": 0}, {"cardinality_limit": 501}, {"cardinality_limit": "2"}, {"cardinality_limit": "x"})]
    asked += [tool(transitions, **{**every, "after": -600, **more}) for more in (
        *({"cardinality_limit": limit} for limit in range(1, 12)), {}, {"cardinality_limit": 0}, {"cardinality_limit": 100}, {"cardinality_limit": 101},
        {"status": ["CRITICAL"], "cardinality_limit": 9}, {"status": []}, {"status": "CLEAR"}, {"status": ["none"]}, {"status": None},
        *({"cardinality_limit": 50, **some} for some in (
            {"nodes": ["child"]}, {"alerts": ["one"]}, {"alerts": ["on*"]}, {"alerts": ["one", "rule"]}, {"metrics": ["test.other"]}, {"metrics": ["test.other", "test.context"]},
            {"instances": ["test.b"]},
            {"classifications": ["Errors"]}, {"types": ["System"]}, {"components": ["none"]}, {"roles": ["sysadmin"]}, {"roles": ["root"]},
            {"cursor": f"1699999000.1700000015000000.{id_of(1)}"}, {"cursor": "0"}, {"cursor": "x"}, {"cursor": ""}, {"cursor": 5}, {"after": -5}, {"before": -15}, {"timeout": 0},
            {"timeout": 1})))]
    return [[*begin, *asked, tool("none"), tool(transitions), {"do": "tool", "name": raised}, {"do": "tool"}, *alarms()[:1]]], \
        [ONE, TWO, PLAIN], SETTINGS, {"a.yaml": RULES}


def who_asks(root):
    """Who may ask, a client that is gone before it gets the answer, and a time that is over: before the first node, or while the answer is made."""
    stream_conf(root)

    def ids(root):
        transition, config = transitions_of(root)[0], definitions_of(root)[0]
        asked = [*alarms(), log(), get("/api/v1/variable", "chart=test.a&variable=value"), get("/api/v1/alarm_variables", "chart=test.a"),
                 get("/api/v1/badge.svg", "chart=test.a&alarm=one&refresh=1"), get("/api/v1/manage/health", "cmd=LIST"),
                 *(alerts(f"options=summary,minify{more}", version) for version in (2, 3) for more in ("", f"&transition={transition}")),
                 *(history(f"{WINDOW}&last=2&options=minify", version) for version in (2, 3)), history(f"options=minify&transition={transition}"),
                 definition(config), get("/api/v2/alert_config", f"config={config}"), get("/api/v1/data", "chart=test.a&after=-5&points=1"),
                 get("/api/v3/data", "contexts=test.*&after=-5&points=1&options=jsonwrap,minify,unaligned&alerts=one")]
        # the second node is asked after the time is over
        times = [("&timeout=1", {}), ("&timeout=-1", {}), ("&timeout=0", {}), *(("&timeout=5", {"slow_ms": ms}) for ms in (1, 3, 6)), ("", {"slow_ms": 10})]
        return [*({**one, "rights": rights} for one in asked for rights in ("anonymous", "none")), *({**one, "gone": 1} for one in asked),
                *({**get(path, query + timeout), **more} for path, query in (
                    ("/api/v3/alerts", "options=summary,instances,minify"), ("/api/v3/alerts", f"options=minify&transition={transition}"),
                    ("/api/v3/alert_transitions", f"{WINDOW}&last=2&options=minify")) for timeout, more in times)]

    begin = [chart(), *CHILD_COMES, values(4, a=100, child__a=1000)]
    return [begin, [*begin, ids]], [ONE], SETTINGS, {"a.yaml": RULES}


def health_is_off(root):
    """An Agent without alerts answers too, and nobody read the settings that say who gets the messages without a recipient."""
    def rows(root):
        # no alert has a log here that says which node this is
        node = {"host_id": uuid.UUID((root / "lib/registry/netdata.public.unique.id").read_text().strip()).bytes}
        return [made_definition(0xc0), *made(1, 1, recipient=None, exec=None, **node), *made(2, 2, **node)]

    asked = [*alarms(), alerts(), history(f"{OF_MADE}&f_role=root"), history(OF_MADE), log(), log("after=1"), tool("list_raised_alerts"), data()]
    seen = [chart(), values(4, a=100)]
    return [seen, [*seen, rows, *asked]], [ONE], "    enabled = no\n"


def many(root):
    """So many alerts that an answer has several pieces of 64 KB. The names are of different lengths, so that a piece can end at any place."""
    rules = [alert(f"many{'x' * (number % 37)}{number}", "calc: $value", "every: 1s", f"warn: $this > {number}", f"info: {'i' * (number % 50)}",
                   on="test.context", kind="template") for number in range(120)]
    steps = [chart(), chart("test.b"), values(5, a=1000, b=10), *alarms(), log(), *(alerts(f"options={one}") for one in (
        "summary,instances,values,minify", "summary,instances,values", "mcp,summary,instances,values")),
             *(history(f"{WINDOW}&last=1000&options={one}") for one in ("minify", "debug", "config,mcp"))]
    return [steps], rules


def digests(lines):
    """The questions, and of each answer only its length and its digest."""
    short = []
    for is_question, group in itertools.groupby(lines, lambda line: line.startswith("== ")):
        text = "".join(group)
        short.append(text if is_question else f"{len(text)} {hashlib.sha256(text.encode('utf-8', 'surrogateescape')).hexdigest()}\n")
    return short


def older(root):
    """The oldest database that an Agent still takes over: a log for each node, no transitions, no summaries, definitions with few columns."""
    first = [chart(labels={"device": "sda"}), chart("test.b", "test.other"), values(4, a=100, b=10), values(4, a=3, b=3)]
    asked = [log(), log("after=1000000003"), *(history(f"{WINDOW}&last=100&options={one}") for one in ("minify", "config", "debug,mcp")),
             alerts(), *alarms()]

    def by_id(root):
        rows = read(root, "cache/netdata-meta.db", "SELECT hash_id FROM alert_hash ORDER BY hash_id")
        return [definition(str(uuid.UUID(bytes=id))) for id, in rows]

    # what was taken over has the time of the start, which is in the window a second later
    return [first, [make_old, chart(labels={"device": "sda"}), values(2, a=3), *asked, chart("test.b", "test.other"), values(4, a=100, b=10), *asked, by_id]], \
        [ONE, TWO, PLAIN], "", None, {"file": 1}


def make_old(root):
    """Makes the database of the last run one of the first version. Returns no steps: it is called before a run."""
    with sqlite3.connect(root / "cache/netdata-meta.db") as db:
        old = ("unique_id, d.alarm_id, alarm_event_id, updated_by_id, updates_id, when_key, duration, non_clear_duration, flags, exec_run_timestamp, "
               "delay_up_to_timestamp, info, exec_code, new_status, old_status, delay, new_value, old_value, last_repeat, name, chart, family, "
               "exec, recipient, units, config_hash_id")
        for host, in db.execute("SELECT DISTINCT host_id FROM health_log").fetchall():
            db.execute(f"CREATE TABLE health_log_{str(uuid.UUID(bytes=host)).replace('-', '_')} AS SELECT {old} FROM health_log h, "
                       "health_log_detail d USING (health_log_id) WHERE host_id = ?", (host,))
            # the driver does not store the node, and the history of a node that is not stored is removed
            db.execute("INSERT INTO host (host_id, hostname, registry_hostname, update_every, os, timezone, tags) "
                       "VALUES (?, 'unittest', 'parent', 1, 'linux', 'UTC', '')", (host,))
        for table in "health_log", "health_log_detail":
            db.execute(f"DROP TABLE {table}")
        gone = {"alert_hash": ("source", "chart_labels", "summary", "time_group_condition", "time_group_value", "time_group_options", "dims_group",
                               "data_source", "kind"),
                "host": ("hops", "memory_mode", "abbrev_timezone", "utc_offset", "program_name", "program_version", "entries", "health_enabled",
                         "last_connected")}
        for table, columns in gone.items():
            for column in columns:
                db.execute(f"ALTER TABLE {table} DROP COLUMN {column}")
        db.execute("PRAGMA user_version = 0")
    return []


SECOND = "health_log_00000000_0000_4000_8000_000000000002"
UNREADABLE = "health_log_00000000_0000_4000_8000_000000000003"


def make_unreadable(db, column):
    db.execute(f"ALTER TABLE {UNREADABLE} DROP COLUMN {column}")
    db.execute(f"ALTER TABLE {UNREADABLE} ADD COLUMN {column} AS (json(name))")  # no JSON: who reads it gets an error


def make_old_tables(root):
    """As `make_old`, with a second node, with one whose events cannot be read, and with tables that are not of a node."""
    make_old(root)
    with sqlite3.connect(root / "cache/netdata-meta.db") as db:
        first, = db.execute("SELECT name FROM sqlite_schema WHERE name LIKE 'health_log_%'").fetchone()
        node = uuid.UUID(SECOND[11:].replace("_", "-")).bytes
        db.execute(f"CREATE TABLE {SECOND} AS SELECT * FROM {first} WHERE unique_id % 2")
        db.execute(f"UPDATE {SECOND} SET recipient = 'of the second', alarm_id = alarm_id + 7")
        db.execute(f"CREATE TABLE {UNREADABLE} AS SELECT * FROM {SECOND}")
        make_unreadable(db, "info")
        db.execute(f"CREATE TABLE health_log_short AS SELECT * FROM {first}")
        db.execute(f"CREATE TABLE health_log_no_guid_{'x' * 40} AS SELECT * FROM {first}")
        db.execute("INSERT INTO host (host_id, hostname, registry_hostname, update_every, os, timezone, tags) VALUES (?, 'second', 'parent', 1, 'linux', 'UTC', '')", (node,))
        db.execute("INSERT INTO chart (chart_id, host_id, type, id) VALUES (x'a1', ?, 'test', 'a')", (node,))
    db.close()
    return []


def test_old_tables(pytestconfig, tmp_path):
    """The logs of two nodes in tables of their own, as in the oldest database, come into the shared ones. A table whose name has no GUID stays, as
    does one whose events cannot be copied: they would be lost."""
    if not pytestconfig.getoption("--agent"):
        pytest.skip("no --agent given")

    def play(program, name, engine):
        root = tmp_path / name
        root.mkdir()
        left(program, root, engine, [[chart(), values(4, a=100), values(4, a=3)], [make_old_tables, chart(), values(1, a=3)]], [ONE], "", None, {"file": 1})
        with sqlite3.connect(root / "cache/netdata-meta.db") as db:
            tables = [name for name, in db.execute("SELECT name FROM sqlite_schema WHERE type = 'table' AND name LIKE 'health_log%' ORDER BY name")]
            assert SECOND not in tables and UNREADABLE in tables and len(tables) == 5, tables
            node = SECOND[11:].replace("_", "").upper()
            rows = db.execute(f"SELECT hex(host_id) = '{node}', h.alarm_id, name, chart, chart_context, h.recipient, h.exec, units, hex(config_hash_id), d.unique_id, d.alarm_id, alarm_event_id, "
                              "updated_by_id, updates_id, when_key, duration, non_clear_duration, flags, exec_run_timestamp, delay_up_to_timestamp, info, exec_code, new_status, old_status, delay, "
                              "new_value, old_value, last_repeat, length(transition_id), global_id > 0, transition_id = last_transition_id "
                              "FROM health_log h, health_log_detail d USING (health_log_id) ORDER BY 1, d.rowid").fetchall()
        db.close()
        assert {row[0] for row in rows} == {0, 1} and all(sum(row[-1] for row in rows if row[0] == node) == 1 for node in (0, 1))
        return [f"{line}\n" for line in (*tables, *rows)]

    check_all(pytestconfig, "old_tables", play)


@pytest.mark.parametrize("column", ["units", "info"])
def test_old_table_stays(pytestconfig, tmp_path, column):
    """The alerts of a node (they have the units) or its events (they have the info) cannot be copied: its table stays, and nothing of it is in the shared ones.
    C removed the table when only the alerts could not be copied."""
    if not pytestconfig.getoption("--agent"):
        pytest.skip("no --agent given")

    def make(root):
        make_old(root)
        with sqlite3.connect(root / "cache/netdata-meta.db") as db:
            first, = db.execute("SELECT name FROM sqlite_schema WHERE name LIKE 'health_log_%'").fetchone()
            db.execute(f"CREATE TABLE {UNREADABLE} AS SELECT * FROM {first}")
            make_unreadable(db, column)
        db.close()
        return []

    left(pytestconfig.getoption("--agent"), tmp_path, "rust", [[chart(), values(4, a=100), values(4, a=3)], [make, chart(), values(1, a=3)]], [ONE], "", None, {"file": 1})
    with sqlite3.connect(tmp_path / "cache/netdata-meta.db") as db:
        nodes = [len(rows) for rows in (db.execute("SELECT DISTINCT host_id FROM health_log").fetchall(), db.execute(f"SELECT unique_id FROM {UNREADABLE}").fetchall(),
                                        db.execute("SELECT 1 FROM health_log_detail WHERE health_log_id IS NULL").fetchall())]
    db.close()
    assert nodes[0] == 1 and nodes[1] > 0 and nodes[2] == 0, nodes


RULES_NEEDED = forms, kinds, copies, odd_rows_of_rules, same_time, same_id, pages, facets, definitions, tools, who_asks, broken
CASES = [pytest.param(case, marks=pytest.mark.rules) if case in RULES_NEEDED else case for case in (
    forms, kinds, gaps, odd_rows, odd_ids, timezones, copies, odd_rows_of_rules, same_time, same_id, pages, facets, node_goes, definitions, names, tools, who_asks, broken,
    health_is_off, many, older)]


@pytest.mark.parametrize("case", CASES, ids=lambda case: case.__name__)
def test_answers(pytestconfig, tmp_path, case):
    if not pytestconfig.getoption("--agent"):
        pytest.skip("no --agent given")

    def play(program, name, engine):
        root = tmp_path / name
        root.mkdir()
        return left(program, root, engine, *case(root))

    check_all(pytestconfig, f"answers_{case.__name__}", play, digests if case is many else lambda lines: lines)


def said(config, root, steps, rules, alert_rules=None, start=STEPS):
    """The answers to the questions among the steps, read."""
    trace = outside.play(agent_of(config), root, [start, *steps], {"a.conf": "".join(rules)}, OFTEN + SETTINGS, rules=alert_rules)
    return [json.loads(r["answer"]) for r in scenario.records(trace, "get")]


@pytest.mark.rules
def test_filters(pytestconfig, tmp_path):
    """`contexts=`, `scope_contexts=` and `alert=` are patterns, for the alerts that there are and for their history, and of both kinds. The words
    of `status=` may have any case."""
    rules = [alert(name, "calc: $value", *LEVELS, on=on) for name, on in (("one", "test.a"), ("other", "test.b"))]
    of_rules = "groups:\n  - name: rules\n    interval: 1s\n    rules:\n" + "".join(
        f"      - {{alert: {name}, expr: 'max by ({BY_NODE}, netdata_chart_id) ({metric})', warning: {{above: 5}}, critical: {{above: 200}}}}\n"
        for name, metric in (("rule", "test_context"), ("rule_other", "test_other")))
    every = {"one", "rule", "other", "rule_other"}
    wanted = {
        "": every, "contexts=test.context": {"one", "rule"}, "contexts=test.other,test.context": every, "contexts=test.*": every,
        "contexts=!test.other,*": {"one", "rule"}, "contexts=none": set(), "contexts=TEST.OTHER": set(), "scope_contexts=test.o*": {"other", "rule_other"},
        "scope_contexts=!test.other,*": {"one", "rule"}, "scope_contexts=test.o*&contexts=test.c*": set(),
        "scope_contexts=test.*&contexts=*.other": {"other", "rule_other"}, "alert=one,rule": {"one", "rule"}, "alert=*o*": {"one", "other", "rule_other"},
        "alert=!rule*,*": {"one", "other"}, "alert=!rule*,*&contexts=*.other": {"other"}}
    statuses = {"WARNING": {"one", "rule"}, "Critical": {"other", "rule_other"}, "RAISED": every, "warning,CRITICAL": every, "Clear": set(), "Active": every}
    steps = [chart(), chart("test.b", "test.other"), values(8, a=100, b=9000), SAVE]
    ask = [one(more) for more in wanted for one in (lambda more: alerts(f"{KEYS}&{more}"), lambda more: history(f"{WINDOW}&last=100&{more}"))]
    ask += [alerts(f"{KEYS}&status={words}") for words in statuses]
    found = said(pytestconfig, tmp_path, [*steps, *ask], rules, {"a.yaml": of_rules})
    for more, shown, transitions in zip(wanted, found[::2], found[1::2]):
        assert {one["nm"] for one in shown["alert_instances"]} == wanted[more], more
        assert {one["nm"] for one in shown["alerts"]} == wanted[more], more
        assert {one["alert"] for one in transitions["transitions"]} == wanted[more], more
        assert transitions["items"]["evaluated"] == len(transitions["transitions"]), more
    for (words, names), shown in zip(statuses.items(), found[2 * len(wanted):]):
        assert {one["nm"] for one in shown["alert_instances"]} == names, words


def test_no_value(pytestconfig, tmp_path):
    """A transition without a value has none, instead of 0."""
    rule = alert("nan", "calc: ($value > 50) ? (nan) : ($value)", *LEVELS)
    rows = [made_definition(0xc0)] + made(1, 1, new_value=0, old_value=None) + made(2, 2, new_value=float("inf"), old_value=-1.5)
    steps = [chart(), *(one for value in (100, 1000, 100) for one in (values(4, a=value), SAVE)), *rows,
             history(f"{WINDOW}&last=100"), history(OF_MADE)]
    found = [[(one["old"]["status"], one["old"].get("value", "none"), one["new"]["status"], one["new"].get("value", "none"))
              for one in reversed(answer["transitions"])] for answer in said(pytestconfig, tmp_path, steps, [rule])]
    assert found[0] == [("UNINITIALIZED", "none", "WARNING", 10), ("WARNING", 10, "CLEAR", "none"), ("CLEAR", "none", "WARNING", 10)]
    assert [(old, new) for _, old, _, new in found[1]] == [("none", 0), (-1.5, "none")]


def test_rule_is_gone(pytestconfig, tmp_path):
    """The transitions of an alert are shown also when the database does not have its rule any more, or never had an id of it."""
    gone = sql(f"DELETE FROM alert_hash WHERE hash_id = {in_sql(bytes_of(0xc1))}")
    steps = [chart(), values(3, a=100), SAVE, made_definition(0xc0), made_definition(0xc1), *made(1, 1), *made(2, 2, config_hash_id=bytes_of(0xc1)),
             *made(3, 3, config_hash_id=None), gone, history(OF_MADE), history(f"{OF_MADE}&f_class=unknown&options=config"),
             history(f"transition={id_of(2)}"), log("chart=test.made")]
    every, unknown, one, entries = said(pytestconfig, tmp_path, steps, [ONE])
    without = (None, None, None)
    ids = [None, id_of(0xc1), id_of(0xc0)]
    assert [(one["config_hash_id"], one["classification"], one["type"], one["component"]) for one in every["transitions"]] == \
        [(None, *without), (id_of(0xc1), *without), (id_of(0xc0), "Errors", "System", "Disk")]
    assert {(option["id"], option["count"]) for facet in every["facets"] if facet["id"] == "f_class" for option in facet["options"]} == \
        {("unknown", 2), ("Errors", 1)}
    assert [one["config_hash_id"] for one in unknown["transitions"]] == ids[:2]
    assert unknown["configurations"] == []
    assert [one["config_hash_id"] for one in one["transitions"]] == ids[1:2]
    assert [(one["config_hash_id"], one["class"], one["source"]) for one in entries] == \
        [("", "Unknown", "Unknown"), (id_of(0xc1), "Unknown", "Unknown"), (id_of(0xc0), "Errors", "line=1,file=made.conf")]


@pytest.mark.rules
def test_info_with_labels(pytestconfig, tmp_path):
    """The text about an alert has the labels of its chart in it, as in the messages and in its history, for each chart its own."""
    rules = """
groups:
  - name: rules
    interval: 2s
    rules:
      - {alert: rule, expr: 'max by (netdata_host_id, netdata_host_name, netdata_chart_id, device) (test_context)', warning: {above: 5},
         annotations: {description: 'Space on {{ $labels.device }}'}}
"""
    one = alert("one", "calc: $value", *LEVELS, "info: Space on ${label:device} of ${family}", on="test.context", kind="template")
    steps = [chart(labels={"device": "/var"}), chart("test.b", labels={"device": "/home"}), values(8, a=100, b=100), SAVE, alerts(KEYS),
             history(f"{WINDOW}&last=100")]
    shown, before = said(pytestconfig, tmp_path, steps, [one], {"a.yaml": rules})
    texts = {("one", "test.a"): "Space on /var of family", ("one", "test.b"): "Space on /home of family",
             ("rule", "test.a"): "Space on /var", ("rule", "test.b"): "Space on /home"}
    assert {(one["nm"], one["ch"]): one["info"] for one in shown["alert_instances"]} == texts
    assert {(one["alert"], one["instance"]): one["info"] for one in before["transitions"]} == texts


@pytest.mark.rules
def test_whole_texts(pytestconfig, tmp_path):
    """Long texts are complete, so that the name in the history finds the alert, also when a letter is where they were cut."""
    name, text = "long_" * 12 + "ä" * 5, "größe " * 100 + "end"
    fields = {"class": "class " * 10 + "end", "type": "type " * 12 + "end", "component": "component " * 6 + "end", "units": "units " * 10 + "end"}
    one = alert(name, "calc: $value", *LEVELS, *(f"{key}: {value}" for key, value in fields.items()), f"info: {text}", f"summary: {text}").replace(
        "sysadmin", "role " * 30 + "end")
    rule = {"alert": f"rule_{name}", "expr": f"max by ({BY_NODE}, netdata_chart_id) (test_context)", "warning": {"above": 5}, "notify": "role" * 30,
            "unit": fields["units"], "labels": {key: value for key, value in fields.items() if key != "units"},
            "annotations": {"description": text, "summary": text}}
    rules = json.dumps({"groups": [{"name": "rules", "interval": "2s", "rules": [rule]}]}, ensure_ascii=False)
    module = "m" * 300
    steps = [chart(module=module), values(8, a=100), SAVE, history(f"{WINDOW}&last=100"), alerts(KEYS)]
    transitions, shown = said(pytestconfig, tmp_path, steps, [one], {"a.yaml": rules})
    assert {one["alert"] for one in transitions["transitions"]} == {name, f"rule_{name}"}
    for one in transitions["transitions"]:
        assert (one["info"], one["summary"], one["units"]) == (text, text, fields["units"])
        assert (one["classification"], one["type"], one["component"]) == (fields["class"], fields["type"], fields["component"])
        assert one["notification"]["to"] in ("role " * 30 + "end", "role" * 30)
    assert module in {one["name"] if "name" in one else one.get("nm") for one in shown["alerts_by_module"]}


@pytest.mark.rules
def test_what_a_rule_is_for(pytestconfig, tmp_path):
    """A rule for a context has a name too, and what it is for is the context, not the name again."""
    of_template = {"alarm": None, "template": "made", "on_key": "test.context"}
    steps = [chart(), chart("test.b", "test.other"), values(8, a=100, b=100), SAVE, made_definition(1, **of_template),
             made_definition(2, alarm="made", template=None, on_key="test.b"), definition(id_of(1)), definition(id_of(2)),
             history(f"{WINDOW}&last=100&options=config")]
    *made_ones, asked = said(pytestconfig, tmp_path, steps, [ONE, PLAIN], {"a.yaml": RULES})
    found = [(one["name"], one["selectors"]["type"], one["selectors"]["on"]) for one in (*made_ones, *asked["configurations"])]
    assert found[:2] == [("made", "template", "test.context"), ("made", "alarm", "test.b")]
    assert set(found[2:]) == {("one", "template", "test.context"), ("plain", "alarm", "test.b"), ("rule", "template", "test.context")}


@pytest.mark.rules
def test_numbers_below_zero(pytestconfig, tmp_path):
    """A script that could not run has the exit code -1."""
    steps = [chart(), values(8, a=100), SAVE, made_definition(0xc0, p_update_every=-1), *made(1, 1, exec_code=-1), made_by_rule(2, 2, exit_code=-1),
             history(f"{OF_MADE}&options=config")]
    answer, = said(pytestconfig, tmp_path, steps, [ONE], {"a.yaml": RULES})
    assert [one["notification"]["exec_code"] for one in answer["transitions"]] == [-1, -1]
    assert answer["configurations"][0]["value"]["update_every"] == -1


@pytest.mark.rules
def test_alert_of_a_transition(pytestconfig, tmp_path):
    """Who asks for the alert of a transition sees that alert, whatever the options are."""
    steps = [chart(), chart("test.b"), values(8, a=100, b=100), SAVE, made_definition(0xc0),
             *made(1, 1, alarm_id=1_000_000_000, chart_context="test.context"), made_by_rule(2, 2),
             *(alerts(f"transition={id_of(id)}{more}") for id in (1, 2) for more in ("", "&options=minify", "&options=values", "&options=summary"))]
    answers = said(pytestconfig, tmp_path, steps, [ONE], {"a.yaml": RULES})
    for name, of_a_kind in ("one", answers[:4]), ("rule", answers[4:]):
        for answer in of_a_kind:
            one, = answer["alert_instances"]
            assert (one["nm"], one["ch"], one["st"], one["ctx"]) == (name, "test.a", "WARNING", "test.context")
        assert ["v" in answer["alert_instances"][0] for answer in of_a_kind] == [False, False, True, False]
        assert ["alerts" in answer for answer in of_a_kind] == [False, False, False, True]


def test_log_of_a_node(pytestconfig, tmp_path):
    """The log of a node is there while the node is not. If the database does not answer, it is an error, not a node without a log."""
    stream_conf(tmp_path)
    steps = [chart(), *CHILD_COMES, values(4, a=100, child__a=100), SAVE, log(node="child"), disconnect(), values(1, a=100), SAVE, log(node="child")]
    alerts_of_child = [ONE.replace("to: sysadmin", "")]
    before, after = said(pytestconfig, tmp_path, steps, alerts_of_child)
    ids = [[one["unique_id"] for one in log] for log in (before, after)]
    assert before and ids[1][-len(before):] == ids[0]
    restart = {"do": "start", "at": 1_700_100_000, "restart": True, "metasync": "steps"}
    restarted, = said(pytestconfig, tmp_path, [chart(), {"do": "load_nodes"}, log(node="child")], alerts_of_child, start=restart)
    assert restarted == after
    assert {(one["exec"], one["recipient"]) for one in restarted} == {("./tell", "root")}

    away = [chart(), values(4, a=100), SAVE, log(), sql("ALTER TABLE health_log RENAME TO away"), log(), log("chart=test.a"),
            sql("ALTER TABLE away RENAME TO health_log")]
    trace = outside.play(agent_of(pytestconfig), tmp_path / "away", [STEPS, *away], {"a.conf": ONE}, OFTEN + SETTINGS)
    there, *failed = scenario.records(trace, "get")
    assert (there["code"], len(json.loads(there["answer"])) > 0) == (200, True)
    for one in failed:
        assert (one["code"], one["type"], one["answer"]) == (500, "text/plain", "Failed to execute SQL query.")


def test_nodes_stay_for_an_answer(pytestconfig, tmp_path):
    """The nodes of an answer cannot be removed while it is written, and after it they can. One that is being removed is not in it."""
    questions = alerts(KEYS), history(), get("/api/v3/nodes"), get("/api/v3/contexts"), get("/api/v3/functions")
    steps = [chart(), values(4, a=100), SAVE, *questions, {"do": "cloud", "what": "busy"}, *questions[:3], {"do": "cloud", "what": "busy", "on": 0}, *questions[:3]]
    answers = said(pytestconfig, tmp_path, steps, [ONE])
    before, busy, after = answers[:3], answers[5:8], answers[8:]
    for shown, count in (before, 1), (busy, 0), (after, 1):
        assert [len(shown[0]["nodes"]), len(shown[1]["transitions"]), len(shown[2]["nodes"])] == [count] * 3

    # the first node is still held when the second one is looked at; no client goes here, but it is looked at
    root = tmp_path / "two"
    root.mkdir()
    stream_conf(root)
    steps = [chart(), *CHILD_COMES, values(4, a=100, child__a=100), *({**question, "gone": 100} for question in questions)]
    trace = outside.play(agent_of(pytestconfig), root, [STEPS, *steps], {"a.conf": ONE}, OFTEN + SETTINGS)
    seen = [(record["code"], record["looks"], record["held"]) for record in scenario.records(trace, "get")]
    assert seen == [(200, 2, 2)] * 5


def test_a_node_that_goes_during_a_request(pytestconfig, tmp_path):
    """The node of a request stays until it is answered. One that is being removed is not found."""
    stream_conf(tmp_path)
    asked = [{**get(f"/{name}/child/api/v1/{call}"), "gone": 100} for name in ("host", "node") for call in ("alarms", "data")]
    asked[1]["query"] = asked[3]["query"] = "chart=test.a"
    steps = [chart(), *CHILD_COMES, values(4, a=100, child__a=100), *asked, {"do": "cloud", "what": "busy"}, *asked, {"do": "cloud", "what": "busy", "on": 0}, *asked,
             {"do": "disconnect", "node": "child"}, {"do": "remove_node", "node": "child"}, *asked]
    trace = outside.play(agent_of(pytestconfig), tmp_path, [STEPS, *steps], {"a.conf": ONE}, OFTEN + SETTINGS)
    # only the query for data looks whether its client is gone, and then it is seen that the node is held
    seen = [(record["code"], record["held"]) for record in scenario.records(trace, "get")]
    assert seen == ([(200, 0), (200, 1)] * 2 + [(404, 0)] * 4) * 2


@pytest.mark.rules
def test_history_ends(pytestconfig, tmp_path):
    """The history is not read to its end when the time for the answer is over, or its client is gone."""
    def many(table, columns, number, count=600, **more):
        of_each = {"health_log_id": "10001", "alarm_id": "5001", "transition_id": "randomblob(16)", "global_id": number, "unique_id": number, **more}
        chosen = ", ".join(of_each.get(name, name) for name in columns)
        return f"INSERT INTO {table} ({', '.join(columns)}) WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {count}) " \
               f"SELECT {chosen} FROM n, {table} WHERE "

    of_health_d = [made_definition(0xc0), *made(1, 0), sql(many("health_log_detail", list(DETAIL), f"{at(0)} + i") + "health_log_id = 10001")]
    of_alerts_d = [made_by_rule(2, 1000), sql(f"WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 600) INSERT INTO transition "
                                              f"SELECT id + i, uuid, alert, node, definition, json_set(record, '$.id', id + i), sent_ms, exit_code "
                                              f"FROM n, transition WHERE uuid = '{id_of(2)}'", **{"in": "alerts.d"})]
    begin = [chart(), values(8, a=100), SAVE]

    def ask(rows, **more):
        root = tmp_path / str(len(list(tmp_path.iterdir())))
        trace = outside.play(agent_of(pytestconfig), root, [STEPS, *begin, *rows, {**history(OF_MADE), **more}], {"a.conf": ONE}, OFTEN + SETTINGS,
                             rules={"a.yaml": RULES})
        assert "alerts.db: " not in (root / "agent.log").read_text(errors="replace"), "an end that is wanted is no error"
        record, = scenario.records(trace, "get")
        return (record["code"], record["answer"], *([record["looks"]] if "gone" in more else []))

    # each look at the clock takes a second: at the beginning, for the only node, after it, and then after 256 and 512 transitions
    question = history(f"{OF_MADE}&timeout=3500")
    for rows, count in (of_health_d, 601), (of_alerts_d, 601):
        code, answer = ask(rows)
        assert (code, json.loads(answer)["items"]["evaluated"]) == (200, count)
        assert ask(rows, query=question["query"])[0] == 200
        assert ask(rows, query=question["query"], slow_ms=1000) == (504, "query timeout")
        code, answer = ask(rows, slow_ms=1000)
        assert (code, json.loads(answer)["items"]["evaluated"]) == (200, count)
        # a look at the client for the only node, and one after 256 transitions: none is read after it
        assert [ask(rows, gone=look) for look in (1, 2)] == [(499, "query interrupted", look) for look in (1, 2)]
    assert ask(of_health_d[:-1], query=question["query"], slow_ms=1000)[0] == 200

    # SQLite skips those that say nothing, and gives none of them
    skipped = many("health_log_detail", list(DETAIL), f"{at(0)} + i", count=20000, new_status="1", old_status="1")
    of_nothing = [*of_health_d[:-1], sql(skipped + "health_log_id = 10001")]
    code, answer = ask(of_nothing)
    assert (code, json.loads(answer)["items"]["evaluated"]) == (200, 1)
    assert ask(of_nothing, query=question["query"], slow_ms=1000) == (504, "query timeout")
    assert ask(of_nothing, gone=2) == (499, "query interrupted", 2)

    slow = {**tool("list_alert_transitions", status=["WARNING"], after=MADE_AT, before=MADE_AT + 100, timeout=4), "slow_ms": 1000}
    trace = outside.play(agent_of(pytestconfig), tmp_path / "tool", [STEPS, *begin, *of_health_d, slow, {**slow, "slow_ms": 0}], {"a.conf": ONE}, OFTEN + SETTINGS)
    assert [record["error"] for record in scenario.records(trace, "tool")] == ["Query failed with response code 504", ""]


EVERY = {"status": ["CRITICAL", "WARNING", "CLEAR", "UNDEFINED", "UNINITIALIZED", "REMOVED"]}


def transitions(**arguments):
    return tool("list_alert_transitions", **{**EVERY, "after": MADE_AT, "before": MADE_AT + 100, **arguments})


def cursor_of(time, number, after=MADE_AT):
    return f"{after}.{at(time)}.{id_of(number)}"


def pages(config, root, steps):
    """What the tool says to each question: its answer with only the numbers of the transitions, which `numbered` has given them, or why there is none."""
    trace = outside.play(agent_of(config), root, [STEPS, chart(), values(8, a=100), SAVE, *steps], {"a.conf": ONE}, OFTEN + SETTINGS, rules={"a.yaml": RULES})
    for record in scenario.records(trace, "tool"):
        if not record["answer"]:
            yield record["error"]
            continue
        page = json.loads(json.loads(record["answer"])["content"][0]["text"])
        yield [int(one["summary"]) for one in page["transitions"]], page.get("nextCursor"), page["items"]


def numbered(time, number, is_rule=False):
    of_rule = {"$.message.annotations": Sql(f"""json('[["summary", "{number}"]]')""")}
    return [made_by_rule(number, time, **of_rule)] if is_rule else made(number, time, summary=str(number))


@pytest.mark.rules
def test_pages_of_the_tool(pytestconfig, tmp_path):
    """The tool gives what its description promises. Its pages together have each transition once, wherever they end between those with the same id,
    and whatever comes between two pages."""
    of_health_d = [(5, 9), (5, 3), (5, 4), (5, 8), (4, 1), (2, 15), (2, 10), (0, 6)]
    of_alerts_d = [(5, 5), (2, 12), (1, 11)]
    rows = [made_definition(0xc0), *itertools.chain(*(numbered(*row) for row in of_health_d), *(numbered(*row, True) for row in of_alerts_d))]
    ordered = sorted(of_health_d + of_alerts_d, key=lambda row: (-row[0], row[1]))
    numbers = [number for _, number in ordered]
    parts = [(most, begin) for most in range(1, len(ordered) + 2) for begin in range(0, len(ordered), most)]
    cursors = [{"cursor": cursor_of(*ordered[begin - 1])} if begin else {} for _, begin in parts]
    third = {"cursor": cursor_of(*ordered[2])}
    # as if they came after the first page: one with the same id that is before the end of that page, one that is after it, and a newer one
    late = [*numbered(5, 2), *numbered(5, 7), *numbered(6, 13)]
    first, most, *wrong = pages(pytestconfig, tmp_path / "first", [
        *rows, transitions(), transitions(cardinality_limit=500), transitions(cardinality_limit=501), transitions(cardinality_limit=0),
        *(transitions(cursor=cursor) for cursor in ("x", str(at(5)), cursor_of(5, 3)[:-1], 5, []))])
    assert first[:2] == most[:2] == (numbers, None)
    assert [first[2]["max_to_return"], most[2]["max_to_return"]] == [100, 500]
    assert wrong == ["cardinality_limit must be between 1 and 500"] * 2 + ["Invalid cursor value"] * 5

    answers = pages(pytestconfig, tmp_path / "pages", [
        *rows, *(transitions(cardinality_limit=most, **cursor) for (most, _), cursor in zip(parts, cursors)), *late, transitions(**third)])
    *answers, after_late = answers
    for (most, begin), (found, cursor, items) in zip(parts, answers):
        end = begin + most
        assert found == numbers[begin:end]
        assert cursor == (cursor_of(*ordered[end - 1]) if end < len(ordered) else None)
        assert (items["matched"], items["before"], items["after"]) == (len(ordered), begin, max(len(ordered) - end, 0))
    assert after_late[0] == [7, *numbers[3:]]


@pytest.mark.rules
def test_pages_of_the_last_minutes(pytestconfig, tmp_path):
    """With a time like `the last 30 seconds` each page is asked later. The pages are nevertheless about the time of the first one."""
    begin = 1_700_000_000 - MADE_AT
    rows = [made_definition(0xc0), *itertools.chain(*(numbered(1_000_000 * (begin + time), number) for number, time in enumerate((1, 3, 5, 7))))]
    question = {"after": -30, "before": 0, "cardinality_limit": 2, "alerts": [f"made{number}" for number in range(4)]}
    steps = [*rows, transitions(**question)]
    (found, cursor, _), = pages(pytestconfig, tmp_path / "first", steps)
    assert found == [3, 2]
    steps += [values(40, a=100), transitions(**question), transitions(**question, cursor=cursor)]
    _, now, second = pages(pytestconfig, tmp_path / "second", steps)
    assert now[0] == []
    assert second[:2] == ([1, 0], None)


# ----------------------------------------------------------------------------
# random

def random_rows(draw):
    """Rows of both kinds, with few values each, so that they often meet."""
    configs = {0xe0 + number: {name: draw.choice(["Errors", "errors", "Latency", "", None, "a b", "a|b"]) for name in ("class", "type", "component")}
               for number in range(5)}
    # the last one is missing
    yield from (made_definition(number, **columns) for number, columns in list(configs.items())[:4])
    taken = set()
    for number in range(1, draw.randint(30, 120)):
        time = draw.randrange(20) * draw.choice([1, 1_000_000])
        name, chart, context = draw.choice(["one", "One", "two", "x" * 60]), draw.choice(["test.a", "test.b", "", None]), draw.choice(["test.made", "Test.Made", ""])
        role, status, old = draw.choice(["root", "sysadmin", "SysAdmin", None, ""]), draw.randint(-2, 4), draw.randint(-2, 4)
        if draw.random() < 0.7:
            yield from made(number, time, host_id=draw.choice([PARENT, CHILD]), config_hash_id=bytes_of(draw.choice(list(configs))), name=name, chart=chart,
                            chart_name=draw.choice([chart, "test.pretty"]), chart_context=context, recipient=role, new_status=status, old_status=old)
        elif time not in taken:
            # the id of such a transition is its time
            taken.add(time)
            yield made_by_rule(number, time, **{"$.place.context": context, "$.place.chart": chart or "", "$.message.notify": role,
                                       "$.message.to": draw.choice(["Clear", "Warning", "Critical"]),
                                       "$.message.from": draw.choice(["Clear", "Warning", "Critical"])})


def random_page(draw):
    more = {"cursor": cursor_of(draw.randrange(20) * draw.choice([1, 1_000_000]), draw.randrange(120), MADE_AT + draw.choice([0, 0, 1]))} if draw.random() < 0.8 else {}
    return transitions(cardinality_limit=draw.choice([1, 2, 3, 10, 100, 500]), **more)


def random_question(draw):
    value = {
        "f_status": ["WARNING", "critical", "CLEAR", "RAISED", "UNDEFINED", "REMOVED", "UNINITIALIZED", "UNKNOWN"], "f_class": ["Errors", "Latency", "a b", "a|b", "unknown"],
        "f_type": ["errors", "Latency", "a b", "unknown"], "f_component": ["Errors", "LATENCY", "unknown"], "f_role": ["root", "sysadmin", "SYSADMIN"],
        "f_node": ["unittest", "child", str(uuid.UUID("00000000-0000-4000-8000-000000000001"))], "f_alert": ["one", "ONE", "two", "x" * 47, "rule"],
        "f_instance": ["test.a", "test.b", "test.pretty"], "f_context": ["test.made", "test.context"]}
    if draw.random() < 0.15:
        return random_page(draw)
    parts = [f"after={MADE_AT + draw.choice([-1, 0, 0, 0, 1, 5])}", f"before={MADE_AT + draw.choice([0, 1, 2, 10, 100, 100])}",
             f"options={','.join(draw.sample(OPTIONS, draw.randint(0, 3)))},minify", f"last={draw.choice([1, 2, 3, 5, 10, 50, 200])}"]
    for name in draw.sample(list(value), draw.choice([0, 1, 1, 2, 3])):
        words = draw.sample(value[name], draw.choice([1, 1, 2]))
        parts.append(f"{name}={draw.choice(['', '', '', '!', '*'])}{draw.choice([',', '|']).join(words)}{draw.choice(['', '', ',*'])}")
    if draw.random() < 0.4:
        parts.append(f"anchor_gi={at(draw.randrange(20) * draw.choice([1, 1_000_000]) + draw.randint(-1, 1))}")
    if draw.random() < 0.2:
        parts.append(draw.choice(["alert=one", "context=test.made", "contexts=test.*", "nodes=child", "scope_nodes=unittest", "nodes=!child|*",
                                  f"transition={id_of(draw.randrange(120))}"]))
    return history("&".join(parts), draw.choice([2, 3]))


@pytest.mark.reference
@pytest.mark.rules
@pytest.mark.parametrize("part", range(4))
def test_random_history(pytestconfig, agents, tmp_path, part):  # noqa: F811
    """Random rows, and random questions about them: the same text from both Agents."""
    shown = 0
    for number in range(part, max(pytestconfig.getoption("--count") // 5000, 4), 4):
        draw = random.Random(f"history {pytestconfig.getoption('--seed')} {number}")
        steps = [*WITH_ROWS, *random_rows(draw), *(random_question(draw) for _ in range(200))]
        found = []
        for program, name, engine in (agents[1], "refc", "c"), (agents[0], "rust", "rust"):
            root = tmp_path / str(number) / name
            root.mkdir(parents=True)
            stream_conf(root)
            found.append(left(program, root, engine, [steps], [ONE], SETTINGS, {"a.yaml": RULES}))
        difference = outside.first_difference(*found)
        assert not difference, f"{number}: {difference}"
        shown += sum('"gi":' in line for line in found[0])
    assert shown > 50, "most of the questions found nothing"


@pytest.mark.parametrize("journal, seen", [("WAL", 1), ("DELETE", 2)])
def test_history_has_a_reader(pytestconfig, tmp_path, journal, seen):
    """The history is read on a connection of its own, which sees only what is committed. With a journal where a reader keeps writers out, the
    connection of all answers."""
    begin = [chart(), values(8, a=100), SAVE, made_definition(0xc0), *made(1, 0)]
    trace = outside.play(agent_of(pytestconfig), tmp_path, [{**STEPS, "file": 1}, *begin, sql("BEGIN"), *made(2, 1), history(OF_MADE), sql("COMMIT"), history(OF_MADE)],
                         {"a.conf": ONE}, f"{OFTEN}{SETTINGS}\n[sqlite]\n    journal mode = {journal}\n")
    assert [json.loads(record["answer"])["items"]["evaluated"] for record in scenario.records(trace, "get")] == [seen, 2]
    assert "SQL: " not in (tmp_path / "agent.log").read_text(errors="replace")
