# SPDX-License-Identifier: GPL-3.0-or-later
"""Everybody who reads the alerts that there are: the API of each version, queries with the alerts of their charts, nodes with their counts,
badges, the shell variables, and the functions about streaming.

test_outside.py asks many of these questions too, but it reads the answers as JSON and sorts them. Here an answer is the text that it is, so
the order of the alerts in it counts, and what is there twice. Only what no two runs have in common is left out: see `plain`.

A fixed case is about one thing that can happen to an alert: its statuses, its chart, its node, its rule, its name. After each step the
readers are asked, often twice: before health looked at the change, and after. `test_random` asks at random moments of random runs.
`test_while_asked` has threads that ask all the time, and `test_memory` repeats what makes and deletes alerts: they show what no answer
does.
"""

import json
import random
import re
import sqlite3
import uuid
from pathlib import Path

import pytest

import outside
import random_engine
import scenario
from test_alert_rules import BY_NODE
from test_behaviors import START, alert
from test_log import SAVE, connect, disconnect, free, stream_conf, when_told, with_metasync
from test_outside import LEVELS, chart, check_all, config, form, values
from test_reference_readers import agents, get, one_after_another  # noqa: F401

STRING = r'"(?:[^"\\]|\\.)*"'
# Labels are in memory in the order of their addresses. So is what the answers collect in labels: the contexts, types and recipients of an
# alert.
LABELS = re.compile(rf'("(?:labels|chart_labels|host_labels)":\{{)((?:\s*{STRING}:{STRING},?)*)(\s*\}})')
COLLECTED = re.compile(rf'("(?:ctx|cls|cp|ty|to|contexts|classifications|components|types|recipients)":\[|\n +\[)((?:{STRING},?)*)(\])')
# What has nothing to do with alerts, or is about this build: the labels of all charts of a query, functions, the machine, the Agent.
OTHERS = re.compile(r'"(?:labels":\[\{|(?:functions|capabilities|hw|os|agents)":[\[{])')
MACHINE = re.compile(r'"os_name":.*', re.DOTALL)
VARIES = [(re.compile(pattern), text) for pattern, text in (
    # the microseconds say how often the clock was read; those of rows that a test made are of one moment, and stay
    (r'("(?:gi|global_id|alert_global_id)":(?!16000000)1[6-9]\d{8})\d{6}(?!\d)', r"\1"),
    (r'("nextCursor":"-?\d+\.(?!16000000)1[6-9]\d{8})\d{6}(?!\d)', r"\1"),
    (r'("(?:\w+_)?ms":)[\d.]+', r"\1T"),
    (r'("(?:v|version|agent_version|rrd_memory_bytes|mem-available)":)(?:"v[^"]*"|"?\d{4,}"?)', r"\1V"),
)]
# Random too: the versions with alerts of alerts.d, which are sums of hashes of random ids. The number tells when they changed.
# Rows that a test made have ids that begin with MADE, and keep them.
MADE = "aaaaaaaa"
IDS = re.compile(rf'(?!{MADE}-){outside.UUID.pattern}|(?<=_hash":)\d{{7,}}', re.IGNORECASE)
KEYS = "options=summary,values,instances"
SILENCE_CHANGED = re.compile(r'msg="(Alarm silencing changed .*)"$')


def without_others(text):
    at, found = 0, []
    while begin := OTHERS.search(text, at):
        depth, end = 0, begin.end() - 1 - begin[0].endswith("[{")
        for token in re.finditer(rf"{STRING}|[\[\]{{}}]", text[end:]):
            depth += {"[": 1, "{": 1, "]": -1, "}": -1}.get(token[0], 0)
            if not depth:
                break
        found += text[at:begin.start()], begin[0].split(":")[0], ":..."
        at = end + token.end()
    return "".join(found) + text[at:]


def in_order(found):
    items = re.findall(rf"\s*{STRING}(?::{STRING})?", found[2])
    return found[1] + ",".join(sorted(items)) + found[3]


def plain(text):
    text = without_others(MACHINE.sub("...", text))
    for pattern, new in VARIES:
        text = pattern.sub(new, text)
    return COLLECTED.sub(in_order, LABELS.sub(in_order, text))


def about_alerts(topology):
    """The columns with counts of alerts in the answer of topology:streaming, which is long."""
    answer = json.loads(topology)["data"]
    for name, table in ("actors", answer["actors"]), ("inbound", answer["tables"]["actor"]["inbound"]["table"]):
        for column, cells in zip(table["columns"], table["values"]):
            if re.search("^hostname$|^health|^alerts", column["id"]):
                yield f"{name} {column['id']} {json.dumps(cells)}"


def tool_said(r):
    """What a tool of the MCP server gave: its code, its error and its text, which has to be the only thing in the result."""
    text = ""
    if r["answer"]:
        result = json.loads(r["answer"])
        text = result["content"][0].pop("text")
        assert result == {"content": [{"type": "text"}]}, result
    return f'{r["code"]} {r["error"]}\n{plain(text)}\n'


def answers(trace, root):
    """Each question and its answer, as lines, and what the log says about silenced alerts, sorted: the engines look at the alerts in
    another order. Ids are random: they are numbered as they come."""
    ids = {}
    first = None

    def number_of(found):
        number = ids.setdefault(found[0].lower(), f"id{len(ids)}")
        return number.upper() if found[0].isupper() else number

    def numbered(text):
        return IDS.sub(number_of, text).replace(str(root), "ROOT")

    for r in scenario.records(trace, "get", "tool"):
        first = first or r["now"]
        if r["r"] == "tool":
            lines = f"== {r['now'] - first} tool {r['name']} {r['arguments']} {tool_said(r)}"
            yield from (numbered(line) for line in lines.splitlines(keepends=True) if line.strip())
            continue
        more = "".join(f" {name}={r[name]!r}" for name in ("expires_in", "no_cache", "header") if name in r and r[name] != outside.FOR_BROWSERS)
        answer = "\n".join(about_alerts(r["answer"])) if "topology" in r["query"] and r["code"] == 200 else plain(r["answer"])
        text = f"== {r['now'] - first} {r['path']}?{r['query']} {r['code']} {r['type']}{more}\n{answer}\n"
        for line in numbered(text).split("\n")[:-1]:
            if line:
                yield line + "\n"
    yield from sorted(found[1] + "\n" for line in open(root / "agent.log", errors="replace") if (found := SILENCE_CHANGED.search(line)))


# ----------------------------------------------------------------------------
# the questions

def alarms(node=None):
    """What version 1 says about all alerts of a node."""
    host = f"/host/{node}" if node else ""
    return [*(get(f"{host}/api/v1/{path}", query) for path, query in (
        ("alarms", "all"), ("alarms", ""), ("alarms_values", "all"), ("alarms_values", ""), ("allmetrics", "format=shell"), ("info", ""))),
            count(node)]


def count(node=None, query=""):
    return get(f"/host/{node}/api/v1/alarm_count" if node else "/api/v1/alarm_count", query)


def of_chart(id, *names, node=None):
    """What version 1 says about the alerts of a chart."""
    host = f"/host/{node}" if node else ""
    return [get(f"{host}/api/v1/chart", f"chart={id}"), get(f"{host}/api/v1/alarm_variables", f"chart={id}"),
            *(get(f"{host}/api/v1/badge.svg", f"chart={id}&alarm={name}") for name in names)]


def alerts(query=KEYS, version=3):
    return get(f"/api/v{version}/alerts", query)


def data(more="", version=3):
    return get(f"/api/v{version}/data", "contexts=test.*&after=-5&points=1&options=jsonwrap,minify,unaligned" + more)


# what else has the counts of a node; the second one tells if alerts were made or changed since the last time
NODES = [get("/api/v3/nodes", "options=minify"), get("/api/v3/node_instances", "options=minify"),
         get("/api/v3/function", "function=topology:streaming")]
VERSIONS = get("/api/v3/versions", "options=minify")
COUNTS = [count(), *(count(None, f"status={status}") for status in ("CRITICAL", "WARNING", "CLEAR", "UNDEFINED", "UNINITIALIZED",
                                                                    "REMOVED"))]
SHORT = [get("/api/v1/alarms_values", "all"), alerts("options=instances,values,minify"), data(), *NODES[:1]]

ONE = alert("one", "calc: $value", *LEVELS)
TWO = alert("two", "calc: $value", *LEVELS, "units: %", on="test.context", kind="template")


def statuses(root):
    """Each status that an alert can have, on one chart and on many, before there are alerts and before anything was collected. Two nodes;
    the second one waits before its alerts are evaluated."""
    stream_conf(root, "    postpone alerts on connect = 25\n")
    rules = [
        alert("low", "calc: $value", *LEVELS, "units: %", "class: Utilization", "type: System", "component: CPU",
              "summary: Low on ${label:device}",
              "info: The device ${label:device} of $family is low", on="test.disk", kind="template"),
        alert("level", "lookup: max -10s at -2s unaligned absolute of value,!x", *LEVELS, "delay: up 1s down 2m multiplier 1.5 max 1h",
              "repeat: warning 1h critical off",
              "options: no-clear-notification", "exec: ./other", on="test.disk", kind="template").replace("sysadmin", "silent"),
        alert("missing", "calc: $none", "every: 2s", "warn: $this > 1", on="test.disk", kind="template"),
        alert("infinite", "calc: $value / 0", "every: 2s", "crit: $this > 1"),
        alert("empty", "lookup: average -5s of none", "every: 5s", "warn: $this > 1"), alert("number", "calc: $value * 2.5", "every: 5s"),
        alert("rare", "calc: $value", "every: 1h", "crit: $this > 1"),
        alert("low", "calc: $value", *LEVELS, on="test.net", kind="template"),
    ]
    of_context = [count(None, f"context=test.disk&status={status}") for status in ("UNINITIALIZED", "UNDEFINED", "CLEAR", "WARNING")]
    shell = get("/api/v1/allmetrics", "format=shell")
    all_of_them = [*alarms(), *COUNTS, *of_context, *of_chart("test.a", "low", "level", "missing", "infinite", "number", "none"), alerts(),
                   data(), data("&options=details"), *NODES, VERSIONS, get("/api/v1/charts")]
    steps = [chart(context="test.disk", labels={"device": "sda"}, family="disk a"), *alarms(), chart("test.b", "test.disk"),
             chart("test.c", "test.net", labels={"device": "eth0"}), chart("test.d", "test.disk"),
             chart("test.never", "test.disk"), connect(), chart(node="child", context="test.disk"),
             values(1, a=100, b=10, c=1000, d=10, child__a=1000), *SHORT, values(2, a=100, b=10, c=1000, d=10, child__a=1000), *SHORT,
             *(alerts(f"options=instances,minify&nodes=child&status={status}") for status in ("uninitialized", "clear")),
             *COUNTS,
             values(12, a=100, b=10, c=1000, d=10, child__a=1000), *all_of_them, *alarms("child"), *of_chart("test.a", "low", node="child"),
             {"do": "obsolete", "chart": "test.d"}, *SHORT, values(12, a=10, b=1000, c=100, child__a=1000), *SHORT, *COUNTS, *of_context,
             shell,
             *of_chart("test.b", "low"), *of_chart("test.c", "low"), *of_chart("test.d", "low"), *of_chart("test.never", "low"),
             *of_chart("test.a", "low", node="child"), alerts("options=summary,mcp"),
             get("/api/v1/badge.svg", "chart=test.a&alarm=number&refresh=auto")]
    return [steps], rules


def charts(root):
    """A chart goes, and comes again with the same id; it becomes obsolete, and is collected again; it gets another name, other labels,
    units, another module and another context. The order of the alerts tells which ones were made again."""
    rules = [ONE, TWO, alert("disk", "calc: $value", *LEVELS, "chart labels: kind=disk", "info: ${label:kind} $family ${label:device}",
                             on="test.context", kind="template"),
             alert("two", "calc: $value + 1", *LEVELS, on="test.other", kind="template"),
             alert("named", "calc: $value", "every: 1s", "crit: $this > 5", on="test.pretty"),
             alert("last", "calc: $value", "every: 1s", "warn: $this > 5", on="test.context", kind="template"),
             alert("module", "calc: $value", *LEVELS, "chart labels: _collect_module=one", on="test.context", kind="template")]
    a, b = chart(labels={"kind": "disk", "device": "sda"}), chart("test.b", labels={"kind": "net"})
    both = values(2, a=100, b=10)
    shown = [*SHORT, *of_chart("test.a", "one", "two", "disk")]

    def change(step, *more):
        return [step, *SHORT, *more, both, *SHORT, *more]

    steps = [a, b, both, both, *shown, *alarms(),
             free("test.a"), *SHORT, values(2, b=10), *shown, *change(a), *of_chart("test.a", "one"),
             {"do": "obsolete", "chart": "test.a"}, *shown, *alarms(), values(3, b=10), *shown, *alarms(), *change(a), *alarms(),
             *change({**a, "name": "pretty"}, *of_chart("test.pretty", "one", "named"), get("/api/v1/allmetrics", "format=shell")),
             *change({**a, "name": "other"}, *of_chart("test.other", "one"), *of_chart("test.pretty", "one")),
             *change({**b, "labels": {"kind": "disk"}}, *of_chart("test.b", "disk")),
             *change({**b, "labels": {"kind": "net"}}, *of_chart("test.b", "disk")),
             *change({"do": "label", "chart": "test.a", "name": "device", "value": "sdb"}, alerts()),
             *change({"do": "labels", "labels": {"role": "other"}}),
             *change({**b, "units": "MiB/s", "family": "new", "every": 2}, *of_chart("test.b", "two"), alerts()),
             *change({**b, "module": "one"}, *of_chart("test.b", "module")), *change({**b, "module": "two"}, *of_chart("test.b", "module")),
             *change({**b, "context": "test.other"}, *of_chart("test.b", "two"), alerts("options=summary,instances&contexts=test.other")),
             free("test.a"), free("test.b"), *shown, values(2), *shown, *alarms(), *NODES]
    return [steps], rules


def long_ago(root):
    """A chart without alerts beside some that have them, one that lost the only one that it had, and one that nothing collects for more
    than a minute."""
    rules = [ONE, alert("other", "calc: $value", *LEVELS, on="test.b"),
             alert("disk", "calc: $value", *LEVELS, "chart labels: kind=disk", on="test.context", kind="template")]
    asked = [*alarms(), *SHORT, *COUNTS, *NODES, alerts(), data("&options=details"), *of_chart("test.b", "other"), *of_chart("test.d")]
    steps = [chart(), chart("test.b"), chart("test.c"), chart("test.d", labels={"kind": "disk"}), values(3, a=100, b=100, c=100, d=100), *asked,
             chart("test.d", labels={"kind": "net"}), {"do": "obsolete", "chart": "test.b"}, values(80, a=100, c=100, d=100), *asked]
    return [steps], rules


def held(root):
    """A chart is deleted while a query still uses it, and made again after that."""
    rules = [ONE, TWO]
    steps = [chart(), chart("test.b"), values(4, a=100, b=10), *SHORT, {"do": "hold", "chart": "test.a"}, free("test.a"), {"do": "let_go"},
             *SHORT, *alarms(), values(2, b=10), *SHORT, chart(units="newer"),
             values(3, a=1000, b=10), *SHORT, *of_chart("test.a", "one")]
    return [steps], rules


def nodes(root):
    """A child without charts; it gets charts, disconnects, returns at once, and after it was archived; it is removed. A node of its own
    that goes offline, and a second start of the Agent."""
    stream_conf(root)
    child = [connect(), chart(node="child"), chart("test.b", node="child")]
    rules = [ONE, TWO, alert("child_only", "calc: $value", *LEVELS, "host labels: role=!parent *", on="test.context", kind="template")]

    def seconds(n, **more):
        return [step for _ in range(n) for step in (values(1, **more), SAVE)]

    everybody = {"a": 100, "child__a": 1000, "child__b": 10, "own__a": 100}
    of_child = [*alarms("child"), *of_chart("test.a", "one", node="child")]
    asked = [*SHORT, *NODES[1:], VERSIONS, count("child"), alerts("options=instances,values,minify&nodes=child"), data("&nodes=child")]
    steps = [connect(), *asked, *of_child, chart(), {"do": "node", "node": "own", "labels": {"role": "own"}}, chart(node="own"),
             *seconds(3, a=100), *asked, *child[1:], *asked, *seconds(4, **everybody), *asked, *of_child,
             disconnect(), *asked, *of_child, *seconds(3, a=100, own__a=10), *asked, *child, *asked, *seconds(5, **everybody), *asked,
             *of_child,
             disconnect(), *seconds(3, a=100), values(150, a=100), *seconds(3, a=100), *asked, *of_child, *child, *asked,
             *seconds(6, **everybody), *asked, *of_child,
             disconnect(), *seconds(2, a=100), connect(), *seconds(3, **everybody), *asked, {"do": "online", "node": "own", "on": 0},
             *seconds(3, **everybody), *asked,
             # its alerts are made when it is back, not when the rules are read again
             {"do": "reload"}, *asked, *seconds(3, **everybody), *asked,
             {"do": "online", "node": "own"}, *seconds(3, **everybody), *asked,
             # as if the first node were a child that sends neither labels nor charts again
             {"do": "disconnect"}, *asked, *seconds(4, **everybody), *asked,
             disconnect(), *seconds(3, a=100), {"do": "remove_node", "node": "child"}, *asked, *of_child, *seconds(2, a=100), *SHORT]
    return [steps, [chart(), *SHORT, *seconds(3, a=100), *SHORT, *child, *SHORT, *seconds(4, a=100, child__a=100),
                    *SHORT]], rules, "[db]\n    cleanup orphan hosts after = 1m\n"


def connections(root):
    """A child connects while its earlier connection ends: it has alerts. One that is refused while the node is away: no reload gives it alerts."""
    stream_conf(root)
    of_child = [chart(node="child"), *SHORT, values(5, a=100, child__a=100), *SHORT, *alarms("child")]
    steps = [chart(), connect(), *of_child, {**connect(), "takes_over": 1}, *of_child,
             disconnect(), values(3, a=100), *SHORT, {**connect(), "refused": 1}, {"do": "reload"}, values(3, a=100), *SHORT, *alarms("child"),
             connect(), *of_child]
    return [steps], [ONE, TWO]


def without_health(root):
    """A child whose alerts are off in stream.conf, beside the first node."""
    stream_conf(root, "    health enabled by default = no\n")
    steps = [chart(), connect(), chart(node="child"), values(4, a=100, child__a=100), *SHORT, *NODES, *alarms("child"),
             *of_chart("test.a", "one", node="child"), disconnect(), *SHORT, *NODES]
    return [steps], [ONE, TWO]


def all_off(root):
    """An Agent that is told to have no alerts still archives a child that left."""
    stream_conf(root)
    child = [connect(), chart(node="child")]
    steps = [chart(), *child, values(4, a=100, child__a=100), *SHORT, *NODES, disconnect(), values(3, a=100), *SHORT, *NODES,
             values(150, a=100), *SHORT, *NODES, *child, values(4, a=100, child__a=100), *SHORT, *NODES]
    return [steps], [ONE, TWO], "[db]\n    cleanup orphan hosts after = 1m\n[health]\n    enabled = no\n"


def rules(root):
    """Alerts that are silenced, disabled and switched off; files that change and are read again: other values, one alert less, one more,
    two with one name. The configuration page makes one
    more: a rule that says nothing about the program that sends its messages."""
    again = [alert("one", "calc: $value * 2", *LEVELS, "units: MiB", "to: other"), alert("three", "calc: $value", *LEVELS),
             alert("both", "calc: $value", *LEVELS, "info: of the chart"),
             alert("both", "calc: $value + 1", *LEVELS, "info: of the context", on="test.context", kind="template")]
    both = values(2, a=100, b=10)
    seen = [*SHORT, get("/api/v1/alarms", "all"), *of_chart("test.a", "one", "two", "both")]

    def change(*steps):
        return [step for one in steps for step in (one, *SHORT, both, *seen)]

    def silence(query):
        return {"do": "silence", "query": query}

    steps = [chart(), chart("test.b"), both, both, *change(
        silence("cmd=SILENCE&alarm=one"), silence("cmd=DISABLE&alarm=two&chart=test.a"), silence("cmd=RESET"), silence("cmd=SILENCE ALL"),
        silence("cmd=DISABLE ALL"), silence("cmd=RESET"),
        {"do": "switch", "alert": "two", "on": 0}, {"do": "switch", "alert": "one", "on": 0}, {"do": "switch", "alert": "two", "on": 1},
        {"do": "switch", "alert": "one", "on": 1}, config("add", "added", json.dumps(form("added"))), {"do": "reload"})]
    steps += [{"do": "file", "name": "a.conf", "text": "".join(again)}, *change({"do": "reload"}), alerts(),
              {"do": "file", "name": "a.conf"}, *change({"do": "reload"}), alerts()]
    return [steps], [ONE, TWO]


def names(root):
    """Names, units, texts, labels, who is told and a node with everything that JSON, SVG and a shell do not like, bytes that are no
    UTF-8, and long names."""
    odd = ['quo"te', "back\\slash", "a b", "<tag>&amp;", "dotted.name", "colon:WARNING", "größe", "bad\udcffbyte", "$dollar`tick'",
           "per%cent%s", "x" * 300, "y" * 1000]
    rules = [alert(name, "calc: $value", *LEVELS, f"units: {units}", f"info: {name[:40]} \"${{label:device}}\" \\ \udcfe",
                   f"summary: <{name[:40]}> \"q\" ${{label:device}}", "class: A \"class\"", "type: T\\",
                   on="test.context", kind="template") for name, units in zip(odd,
                                                                              ['"', "\\", "<b>", "%", "'", "é", "\udcfd", "a b", "", "$(x)",
                                                                               "u" * 200, "y"])]
    rules.append(alert("on.pretty", "calc: $value", *LEVELS, "units: %", on="test.b").replace("sysadmin", 'to"\\<é>\'\udcff'))
    node, guid = 'q"b\\s</>&\'é', "00000000-0000-4000-8000-000000000001"
    steps = [chart(labels={"device": 's"d\\a <1>'}, family='f"a\\m'), chart("test.b", name='pre"tty na/me', units='"\\<'),
             values(4, a=100, b=10), *alarms(), get("/api/v1/chart", "chart=test.a"), get("/api/v1/alarm_variables", "chart=test.a"),
             *of_chart("test.b", "on.pretty"), *(get("/api/v1/badge.svg", f"chart=test.a&alarm={name}") for name in odd[:11]
                                                 if "&" not in name and "%" not in name), alerts(), alerts(KEYS + ",mcp"), data(),
             data("&options=details"),
             *(alerts(f"options=instances,minify&alert={name}") for name in ("dotted.*", "colon:WARNING", "a b", "gr*")),
             *(data(f"&alerts={name}") for name in ("colon:WARNING", "colon:WARNING:WARNING", "dotted.name", "a b", "quo*")),
             {"do": "node", "node": node}, chart(node=node), values(3, **{f"{node}__a": 100}), *alarms(guid), alerts(KEYS + ",mcp")]
    return [steps], rules


def groups(root):
    """What the alerts have in common: recipients that begin like the silent one, long names of collectors, classes that are the same or
    nothing as the name of a label, and rules that no chart has."""
    classes = "A b", "A_b", "<A> b", "b" * 210, "b" * 201, "...", "_", "ä"
    rules = [alert("same", "calc: $value", *LEVELS, f"class: {name}", f"type: {name[::-1]}", f"component: {number}",
                   on=f"test.net{number}", kind="template").replace("sysadmin", f"{name} silent") for number, name in enumerate(classes)]
    rules += [alert(f"to{number}", "calc: $value", *LEVELS, on="test.net0", kind="template").replace("sysadmin", to)
              for number, to in enumerate(("silent", "silently", "silent other", "Silent", "other"))]
    rules.append(alert("nowhere", "calc: $value", *LEVELS, "class: Nowhere", on="test.none"))
    modules = "a" * 40, "b" * 126, "b" * 127, "b" * 128, "b" * 200, "[unset]", "c d", None
    steps = [chart(f"test.{id}", f"test.net{number}", **({"module": module} if module else {}))
             for number, (id, module) in enumerate(zip("abcdefgh", modules))]
    steps += [values(4, **{id: 100 for id in "abcdefgh"}), alerts(), alerts(KEYS + ",long-keys,mcp"), alerts("options=summary,minify")]
    return [steps], rules


def by_transition(root):
    """What each alert shows as its last transition finds this alert, and no other."""
    shown = [r["answer"] for r in scenario.records(root / "trace.jsonl", "get") if "/alerts" in r["path"] and r["query"] == KEYS][0]
    last = dict.fromkeys(one["tr_i"] for one in json.loads(shown)["alert_instances"])
    return [alerts(f"{KEYS}&transition={one}") for one in last]


def filters(root):
    """Alerts, charts and nodes by name, status, context and transition; patterns that match nothing, all but one, a name with its status;
    limits."""
    stream_conf(root)
    rules = [alert("one", "calc: $value", *LEVELS, on="test.disk", kind="template"),
             alert("two", "calc: $value / 10", *LEVELS, on="test.disk", kind="template"),
             alert("three", "calc: $none", "every: 1s", on="test.disk", kind="template"),
             alert("one", "calc: $value", *LEVELS, "class: Errors", "type: Net", "summary: Of the net",
                   on="test.net", kind="template"),
             alert("plain", "calc: $value", *LEVELS, on="test.b").replace("sysadmin", "silent")]
    begin = [chart(context="test.disk"), chart("test.b", "test.disk"), chart("test.c", "test.net"), chart("test.d", "test.empty"),
             connect(), chart(node="child", context="test.disk"), chart("test.c", "test.net", node="child"),
             values(6, a=100, b=1000, c=10, d=10, child__a=10, child__c=700)]
    states = ("critical", "warning", "clear", "undefined", "uninitialized", "raised", "raised,clear", "critical|undefined", "none",
              "CRITICAL")
    some = "options=summary,instances,minify&"
    v3 = [f"{some}status={status}" for status in states] + [some + query for query in (
        "alert=one", "alert=t*", "alert=!one|*", "alert=!one *", "alert=!one", "alert=none", "alert=*o*", "alert=ONE", "alert=one|plain",
        "alert=t*|one&status=clear", "nodes=child", "nodes=!child|*", "nodes=none", "scope_nodes=child", "scope_nodes=child&nodes=unittest",
        "contexts=test.net", "contexts=*.disk", "scope_contexts=test.net", "scope_contexts=test.empty", "scope_contexts=none",
        "scope_contexts=test.*&contexts=!test.net|*", "scope_contexts=!test.net|*", "nodes=child&contexts=test.net&status=critical",
        "cardinality_limit=1", "transition=none", "after=-3", "after=-1000&before=-500")]
    mcp = [f"options=mcp,{more}" for more in ("summary", "instances", "values", "summary,instances,values",
                                              "summary,instances,rfc3339&cardinality_limit=2",
                                              "summary,instances&cardinality_limit=1&alert=t*", "instances&status=raised")]
    plain_ones = ["", "options=summary", "options=values", "options=instances,long-keys,rfc3339",
                  "options=summary,values,instances,long-keys", "options=summary,minify,config"]
    patterns = ("one", "two", "none", "!one", "!one *", "!one|*", "!two|*", "*", "!*", "*:WARNING", "*:CRITICAL", "one:CLEAR",
                "one:CRITICAL|two:WARNING", "one:*", "!one:CRITICAL|*", "!one:CRITICAL|two", "!*:CLEAR|*", "!two:CLEAR,*",
                "three:UNDEFINED", "*:UNDEFINED", "*:RAISED", "one:clear", "plain", "t*:CLEAR", "!two|one", "two,plain")
    queries = [data(f"&alerts={pattern}") for pattern in patterns]
    kinds = ("", "&options=details", "&options=details,long-keys", "&cardinality_limit=1", "&options=mcp&cardinality_limit=1",
             "&options=mcp&cardinality_limit=2", "&group_by=instance", "&group_by=node", "&nodes=child", "&scope_nodes=child",
             "&contexts=test.net", "&instances=test.b", "&scope_instances=*@child", "&dimensions=none", "&contexts=none")
    queries += [data(kind, version) for version in (2, 3) for kind in kinds]
    counted = [count(None, query) for query in ("context=test.disk", "context=test.disk,test.net", "context=test.disk|test.disk",
                                                "ctx=test.net&context=test.disk", "context=none", "context=",
                                                "status=clear&context=test.disk", "status=raised", "status=x",
                                                "status=WARNING&status=CLEAR", "context=test.d*", "status=UNDEFINED&context=test.disk")]
    weights = [get("/api/v3/weights", f"contexts=test.*&after=-10&method=value&options=minify&alerts={pattern}")
               for pattern in ("one", "two:WARNING", "none", "!one|*")]
    looks = ("label=a_b", "units=x", "precision=2&multiply=3&divide=7", "divide=0", "refresh=auto", "refresh=9", "refresh=-1",
             "value_color=blue&label_color=red", "scale=200", "options=abs", "fixed_width_lbl=50&fixed_width_val=60", "dimension=value")
    badges = [get("/api/v1/badge.svg", f"chart=test.b&alarm=one&{look}") for look in looks]

    asked = [*(alerts(query) for query in v3 + mcp + plain_ones), alerts("options=summary,instances", 2), *queries, *counted,
             count("child", "context=test.net"), *weights, *badges]
    return [[*begin, alerts(), *asked], [*begin, by_transition, alerts()]], rules


def same_name(root):
    """A chart has the name that is the id of another one, and only that one has the alert. For its badge see `test_badge_of_a_name`."""
    rule = alert("only", "calc: $value", *LEVELS, on="test.disk", kind="template")
    steps = [chart(name="b"), chart("test.b", "test.disk", name="other"), values(4, a=100, b=1000), *SHORT,
             *of_chart("test.a"), *of_chart("test.b", "only"), *of_chart("test.other", "only")]
    return [steps], [rule]


def same_number(root):
    """Alerts of two nodes may have the same number, since Agents take it from the clock. The driver gives each node its own ones, so here
    an old transition of the first node gets the number of an alert of the child: who asks for this transition must not see the child."""
    stream_conf(root)

    def renumber(root):
        with sqlite3.connect(root / "state.db") as db:
            (row,
             id), = db.execute("SELECT rowid, transition_id FROM health_log_detail WHERE alarm_id = 1000000000 ORDER BY unique_id LIMIT 1")
            db.execute("UPDATE health_log_detail SET alarm_id = 1001000000 WHERE rowid = ?", (row,))
        return [alerts(f"{KEYS}&transition={uuid.UUID(bytes=id)}")]

    begin = [chart(), connect(), chart(node="child"), values(4, a=100, child__a=1000)]
    # found after the restart, when both nodes have their alerts again
    return [[*begin, alerts()], [*begin, alerts(), renumber]], [ONE, TWO]


def told(root):
    """While the messages of a pass are sent, all readers have the new statuses. A chart goes in this moment."""
    asked = [*SHORT, count(), *NODES, VERSIONS, alerts(), *of_chart("test.a", "one"),
             *(alerts(f"options=instances,minify&status={status}") for status in ("raised", "critical", "clear"))]
    steps = [chart(), chart("test.b"), values(4, a=10, b=10), *asked, when_told("one", *asked), values(3, a=100, b=10), *asked,
             when_told("two", *asked, free("test.b"), *asked), values(3, a=10), *asked,
             chart("test.b"), values(3, a=10, b=1000), *asked]
    return [steps], [ONE, TWO]


def beside(root):
    """The alerts of alerts.d are in some answers beside those of health.d: of two charts, a node and all nodes, some with the name of an
    alert of health.d."""
    stream_conf(root)
    text = f"""
groups:
  - name: beside
    interval: 2s
    rules:
      - {{alert: one, expr: 'max by ({BY_NODE}, device) (test_context{{netdata_dimension_name="value"}})', warning: {{above: 5}},
         critical: {{above: 50}}, unit: "%", notify: other,
         annotations: {{summary: 'The "{{{{ $labels.device }}}}" has {{{{ $value }}}}'}}}}
      - {{alert: of_node, expr: 'sum by ({BY_NODE}) (test_context{{netdata_dimension_name="value"}})', warning: {{above: 50}}}}
      - {{alert: of_low, expr: '100 * sum by ({BY_NODE}) (test_context{{netdata_dimension_name="value"}})', warning: {{above: 50}}, notify: silent}}
      - {{alert: of_all, expr: 'sum(test_context{{netdata_dimension_name="value"}})', critical: {{above: 500}}}}
"""
    asked = [*alarms(), *SHORT, alerts(), alerts(KEYS + ",mcp"), *(alerts(f"options=summary,instances,minify&{query}")
                                                                   for query in ("status=raised", "status=clear", "alert=of_*",
                                                                                 "nodes=child", "scope_contexts=test.context",
                                                                                 "contexts=none", "contexts=none&status=raised")), *NODES[1:],
             VERSIONS, *COUNTS,
             *of_chart("test.a", "one", "of_node"), data("&alerts=one"), data("&alerts=of_*"), count("child")]
    steps = [chart(labels={"device": "sda"}), chart("test.b", labels={"device": "sdb"}), connect(),
             chart(node="child", labels={"device": "sda"}), values(20, a=10, b=100, child__a=10), *asked,
             # only alerts of alerts.d are raised
             values(20, a=3, b=3, child__a=3), *asked,
             values(20, a=1000, b=1000, child__a=10000), *asked,
             free("test.b"), values(20, a=10, child__a=10), *asked, disconnect(), values(20, a=10), *asked,
             {"do": "file", "in": "alerts.d", "name": "a.yaml"}, {"do": "reload"}, values(4, a=10), *asked]
    return [steps], [ONE, TWO], "    postpone alarms during hibernation for = 0\n", {"a.yaml": text}


def found(root):
    """The last transitions of both kinds of alerts find their alerts, also when the other kind has one with this name."""
    stream_conf(root)
    text = f"""
groups:
  - name: found
    interval: 2s
    rules:
      - {{alert: one, expr: 'max by ({BY_NODE}, device) (test_context{{netdata_dimension_name="value"}})', warning: {{above: 5}}}}
      - {{alert: of_all, expr: 'sum(test_context{{netdata_dimension_name="value"}})', critical: {{above: 500}}}}
"""
    begin = [chart(labels={"device": "sda"}), chart("test.b", "test.net", labels={"device": "sdb"}), connect(),
             chart(node="child", labels={"device": "sda"}), values(20, a=100, b=1000, child__a=1000)]
    return [[*begin, alerts()], [*begin, by_transition, alerts()]], [ONE, TWO], "", {"a.yaml": text}


def texts(root):
    """`$green` and `$red` are numbers in an expression, also where they begin a longer name: such a text is no expression any more. And
    contexts that are only a part of one, or none."""
    lines = "every: 1s", "green: 5", "red: 10"
    rules = [alert("good", "calc: $value * $green", "warn: $this > ${red}", "crit: $this > $red * 10", *lines),
             alert("bad", "calc: $value + $green + $greenest", "warn: $value > $green", "crit: $this > $red + $reddest", *lines),
             alert("worse", "calc: $value", "warn: $greenest > $green", *lines)]
    counted = [count(None, f"context={context}") for context in ("", ",", ",|,", "test.contex", "test.context", "test.context.", ",test.context")]
    return [[chart(), values(3, a=70), *alarms(), alerts(), *counted]], rules


CASES = [statuses, charts, long_ago, held, nodes, connections, without_health, all_off, rules, names, groups, texts, filters, same_name,
         same_number, told, *(pytest.param(case, marks=pytest.mark.rules) for case in (beside, found))]


@pytest.mark.parametrize("case", CASES, ids=lambda case: case.__name__)
def test_readers(pytestconfig, tmp_path, case):
    if not pytestconfig.getoption("--agent"):
        pytest.skip("no --agent given")

    def play(program, name, engine):
        root = tmp_path / name
        root.mkdir()
        return left(program, root, engine, *case(root))

    check_all(pytestconfig, f"readers_{case.__name__}", play)


ROUNDS = 500
# without this, health looks at a node that has no alerts yet every ten seconds only
OFTEN = "[health]\n    run at least every = 1s\n"


def left(program, root, engine, runs, rules, conf="", alert_rules=None, start=None):
    """The answers in the runs of a scenario. start: more members for the first step of each run."""
    found = []
    for number, steps in enumerate(runs):
        steps = [one for step in steps for one in (step(root) if callable(step) else [step])]
        # the metadata thread runs in steps only for who has such steps: health waits for it after each alert that goes
        first = {"do": "start", "at": START + 100_000 * number, "labels": {"role": "parent"}, **(start or {}),
                 **({"metasync": "steps"} if SAVE in steps else {}), **({"restart": True} if number else {})}
        trace = outside.play(Path(program).resolve(), root, [first, *steps], {"a.conf": "".join(rules)}, OFTEN + conf, engine=engine,
                             rules=alert_rules)
        found += answers(trace, root)
    return found


def question(draw):
    """One of the questions above with a name, a status, a chart, a context or a node that a random run may have, or not."""
    names = [*random_engine.ALERTS, "t*", "!one|*", "*", "none", "one|two"]
    states = ["CLEAR", "WARNING", "CRITICAL", "UNDEFINED", "UNINITIALIZED", "REMOVED", "RAISED"]
    name, status, id, context = (draw.choice(all) for all in (names, states, random_engine.CHARTS, random_engine.CONTEXTS))
    node = draw.choice([None, None, "child", "web"])
    host = f"/host/{node}" if node else ""
    v3 = draw.choice([KEYS, "options=summary,minify", "options=instances,minify", "options=values,minify",
                      "options=mcp,summary,instances,values", "options=summary,values,instances,long-keys,rfc3339"])
    return draw.choice([
        *alarms(node), *NODES, VERSIONS, count(node, f"status={status}"), count(node, f"context={context}"),
        count(node, f"status={status}&context={context},test.net"),
        count(node, "context=,"), count(node, f"context={context[:-1]}"),
        *(get(f"{host}/api/v1/{path}", f"chart={id}") for path in ("chart", "alarm_variables")),
        get(f"{host}/api/v1/badge.svg", f"chart={id}&alarm={name}&refresh=auto"),
        get(f"{host}/api/v1/charts"), alerts(v3), alerts(f"{v3}&alert={name}"), alerts(f"{v3}&status={status.lower()}"),
        alerts(f"{v3}&alert={name}&status=raised,{status.lower()}"), alerts(f"{v3}&scope_contexts={context}"),
        alerts(f"{v3}&nodes={node or '*'}"), alerts(f"{v3}&contexts={context}&status={status.lower()}"),
        alerts(f"options=mcp,{draw.choice(['summary', 'instances', 'values', 'summary,values,rfc3339'])}&cardinality_limit={draw.randint(1, 9)}"),
        data(), data(f"&alerts={name}"), data(f"&alerts={name}:{status}"),
        data(f"&alerts=!{name}:{status}|*"), data(f"&options=details&contexts={context}", draw.choice([2, 3])),
        data(f"&group_by=instance&nodes={node or '*'}"),
        get("/api/v3/weights", f"contexts=test.*&after=-10&method=value&options=minify&alerts={name}"),
    ])


@pytest.mark.reference
@pytest.mark.parametrize("part", range(4))
def test_random(pytestconfig, agents, tmp_path, part):  # noqa: F811
    """Random runs, with a child that comes and goes, and random questions after each step: the same text from both Agents."""
    asked = shown = 0
    for number in range(part, pytestconfig.getoption("--count") // 100, 4):
        draw = random.Random(f"alerts {pytestconfig.getoption('--seed')} {number}")
        runs, alert_files, conf = random_engine.scenario(draw)
        root = tmp_path / str(number)
        for name in "refc", "rust":
            (root / name).mkdir(parents=True)
            stream_conf(root / name)
        for at, steps in enumerate(one_after_another(runs)):
            steps = with_metasync(draw, steps, at > 0)
            first = next(i for i, step in enumerate(steps) if step["do"] == "run")
            steps = steps[:first] + [one for step in steps[first:] for one in (step,
                                                                               *(question(draw) for _ in range(draw.choice([0, 1, 3]))))]
            # nothing can be asked after a crash
            if steps[-1]["do"] != "crash":
                steps += [*alarms(), *alarms("child"), alerts(), data(), *NODES, VERSIONS]
            found = [list(answers(outside.play(program, root / name, steps, alert_files, conf, engine), root / name))
                     for program, name, engine in ((agents[1], "refc", "c"), (agents[0], "rust", "rust"))]
            difference = outside.first_difference(*found)
            assert not difference, f"{number}, run {at}: {difference}"
            asked += sum(line.startswith("== ") for line in found[0])
            shown += sum('"tr_i"' in line for line in found[0])
    assert asked and shown, "nobody saw an alert"


def agent_of(config):
    if not config.getoption("--agent"):
        pytest.skip("no --agent given")
    return Path(config.getoption("--agent")).resolve()


def asked(agent, root, steps, *rules):
    """The answers to the questions among the steps."""
    trace = outside.play(agent, root, [{"do": "start"}, *steps], {"a.conf": "".join(rules)}, OFTEN)
    return [r["answer"] for r in scenario.records(trace, "get")]


def pairs(members):
    """For json.loads: what has alerts as members keeps all of them, also two with the same name."""
    return members if any(isinstance(value, dict) for _, value in members) else dict(members)


# In these cases the C engine did something else, so there is no reference for them.

def test_deleted_while_held(pytestconfig, tmp_path):
    """A chart that is deleted has no alerts any more, also while a query still uses it. Those of other charts stay."""
    gone = [get("/api/v1/alarms", "all"), VERSIONS]
    steps = [chart(), chart("test.b"), values(4, a=100, b=100), {"do": "hold", "chart": "test.a"}, get("/api/v1/alarms", "all"),
             free("test.a"), *gone, values(2, b=100), {"do": "let_go"}, *gone]
    before, held, version_held, after, version_after = asked(agent_of(pytestconfig), tmp_path, steps, ONE, TWO)
    assert set(json.loads(before)["alarms"]) == {"test.a.one", "test.a.two", "test.b.two"}
    assert set(json.loads(held)["alarms"]) == set(json.loads(after)["alarms"]) == {"test.b.two"}
    # it counts each alert that is made or deleted
    assert len({json.loads(answer)["versions"]["alerts_hard_hash"] for answer in (version_held, version_after)}) == 1


def test_made_while_held(pytestconfig, tmp_path):
    """A chart is deleted while a query still uses it, and one with the same id is made meanwhile: that one gets its alerts at once, and
    keeps them when the old one goes. Nobody sees those of the old one any more."""
    steps = [chart(), values(4, a=100), {"do": "hold", "chart": "test.a"}, free("test.a"), chart(units="new"), values(3, a=1000),
             get("/api/v1/alarms", "all"), get("/api/v1/chart", "chart=test.a"), {"do": "let_go"}, values(3, a=1000),
             get("/api/v1/alarms", "all"), get("/api/v1/chart", "chart=test.a")]
    found = asked(agent_of(pytestconfig), tmp_path, steps, ONE, TWO)
    for all_alerts, its_chart in (found[:2], found[2:]):
        assert all_alerts.count('"test.a.one":') == all_alerts.count('"test.a.two":') == 1
        assert json.loads(all_alerts)["alarms"]["test.a.one"]["value"] == 100
        assert list(json.loads(its_chart)["alarms"]) == ["one", "two"]
        assert json.loads(its_chart)["alarms"]["one"]["units"] == "new"


def test_long_names(pytestconfig, tmp_path):
    """A name is cut after 1024 bytes. Each chart gets the alert, and names that are the same then are one alert: the first."""
    rules = [alert("y" * 1100 + end, f"calc: {value}", *LEVELS, on="test.context", kind="template") for end, value in (("a", 7), ("b", 8))]
    steps = [chart(), chart("test.b"), values(4, a=100, b=100), get("/api/v1/alarms_values", "all")]
    answer, = asked(agent_of(pytestconfig), tmp_path, steps, *rules)
    assert [(key, one["value"]) for key, one in dict(json.loads(answer, object_pairs_hook=pairs))["alarms"]] == [
        (f"{id}." + "y" * 1024, 7) for id in ("test.a", "test.b")]


def test_badge_of_a_name(pytestconfig, tmp_path):
    """The badge of a chart is not about the alert of another one that has the name of this one as its id."""
    rule = alert("only", "calc: $value", *LEVELS, on="test.disk", kind="template")
    steps = [chart(name="b"), chart("test.b", "test.disk", name="other"), values(4, a=100, b=1000),
             *(get("/api/v1/badge.svg", f"chart={id}&alarm=only") for id in ("test.a", "test.b"))]
    nothing, its_own = asked(agent_of(pytestconfig), tmp_path, steps, rule)
    assert "chart not found" in nothing or "alarm not found" in nothing
    assert "not found" not in its_own and "100" in its_own


def test_status_while_told(pytestconfig, tmp_path):
    """Who gets a message and looks finds the alert."""
    steps = [{"do": "start"}, chart(), values(4, a=10), when_told("one", alerts("options=instances,minify&status=raised")),
             values(1, a=100)]
    trace = outside.play(agent_of(pytestconfig), tmp_path, steps, {"a.conf": ONE}, OFTEN)
    (shown,) = scenario.records(trace, "get")
    assert [one["nm"] for one in json.loads(shown["answer"])["alert_instances"]] == ["one"]


def test_all_show_the_same(pytestconfig, tmp_path):
    """An alert is in each list and in each count as long as it exists: also a raised one whose chart became obsolete, and one whose
    chart was never collected."""
    rules = [alert("one", "calc: $value", *LEVELS, on="test.context", kind="template")]
    asked_for = [get("/api/v1/alarms", "all"), get("/api/v1/alarms", ""), get("/api/v1/alarms_values", "all"), alerts("options=instances"),
                 count(), count(None, "status=CLEAR"), count(None, "status=UNINITIALIZED"), count(None, "context=test.context&status=WARNING"),
                 get("/api/v1/info", ""), get("/api/v1/charts", ""), get("/api/v3/nodes", ""), data(), data("&options=details")]
    steps = [chart(), chart("test.b"), chart("test.never"), values(6, a=10, b=100), {"do": "obsolete", "chart": "test.b"}, values(3, a=10),
             *asked_for]
    (everything, raised, only_values, shown, how_many, clear, uninitialized, of_context, info, every_chart, nodes_, summary,
     details) = map(json.loads, asked(agent_of(pytestconfig), tmp_path, steps, *rules))
    statuses = {"test.a": "CLEAR", "test.b": "WARNING", "test.never": "UNINITIALIZED"}
    for alarms_ in everything, only_values:
        assert {name.removesuffix(".one"): one["status"] for name, one in alarms_["alarms"].items()} == statuses
    assert list(raised["alarms"]) == ["test.b.one"]
    assert {one["ch"]: one["st"] for one in shown["alert_instances"]} == statuses
    assert how_many == clear == uninitialized == of_context == [1]
    assert info["alarms"] == {"normal": 2, "warning": 1, "critical": 0}
    assert every_chart["alarms_count"] == 3
    assert nodes_["nodes"][0]["health"]["alerts"] == {"critical": 0, "warning": 1, "clear": 1, "undefined": 0, "uninitialized": 1}
    # a data query is only about the charts with samples
    assert summary["summary"]["alerts"] == [{"nm": "one", "cl": 1, "wr": 1}]
    (of_node,) = details["detailed"]["nodes"].values()
    assert {name: one["alerts"]["one"]["st"] for name, one in of_node["contexts"]["test.context"]["instances"].items()} == \
        {"test.a": "CLEAR", "test.b": "WARNING"}


def test_counted_once(pytestconfig, tmp_path):
    """An alert counts once, however often the question has the context of its chart."""
    steps = [chart(), chart("test.b", "test.other"), values(3, a=100, b=100),
             *(count(None, f"context={words}") for words in ("test.context", "test.context|test.context", "test.context,test.other, test.context",
                                                            "test.none|test.other|test.other", "test.none|test.none"))]
    found = asked(agent_of(pytestconfig), tmp_path, steps, alert("one", "calc: $value", *LEVELS), alert("other", "calc: $value", *LEVELS, on="test.b"))
    assert [json.loads(one) for one in found] == [[1], [1], [2], [1], [0]]


def coming_and_going(rounds):
    """Charts, a node, statuses and rules that come and go."""
    for number in range(rounds):
        yield from (chart(labels={"device": f"a{number}"}), chart("test.b", labels={"device": f"b{number}"}), connect(),
                    chart(node="child"), values(3, a=100, b=10, child__a=1000), values(2, a=10, b=1000, child__a=10),
                    free("test.b"), values(1, a=10, child__a=10), disconnect(), {"do": "reload"}, values(1, a=1000), free("test.a"))


def test_shell_lines(pytestconfig, tmp_path):
    """Scripts run the answer for the shell, so there is nothing in it but comments and variables of the Agent."""
    page = form("page")
    page["rules"][0]["config"]["value"]["units"] = "u\nPAGE=1"
    steps = [{"do": "start"}, chart(), config("add", "page", json.dumps(page)), values(4, a=10), get("/api/v1/allmetrics", "format=shell")]
    trace = outside.play(agent_of(pytestconfig), tmp_path, steps, {"a.conf": ONE}, OFTEN)
    _, shell = scenario.records(trace, "get")
    lines = shell["answer"].splitlines()
    assert any(line.startswith("NETDATA_ALARM_TEST_A_PAGE_") for line in lines)
    assert [line for line in lines if line and not line.startswith(("#", "NETDATA_"))] == []


def test_while_asked(pytestconfig, tmp_path):
    """Four threads ask all the time, while alerts are made, change and are freed. What they get is not looked at, only that the Agent
    lives, and says the same in the end as one that nobody asked."""
    asked = [*alarms(), *alarms("child"), *of_chart("test.a", "one", "two"), *of_chart("test.b", "two"),
             *of_chart("test.a", "two", node="child"), alerts(), alerts(KEYS + ",mcp"), data(), data("&alerts=two:WARNING"), *NODES,
             VERSIONS, *COUNTS]
    last = [chart(), values(3, a=100), get("/api/v1/alarms_values", "all"), count()]
    found = []
    for name, begin, end in ("quiet", [], []), ("asked", [{"do": "ask", "questions": asked}], [{"do": "ask"}]):
        root = tmp_path / name
        root.mkdir()
        stream_conf(root)
        trace = outside.play(agent_of(pytestconfig), root, [{"do": "start"}, *begin, *coming_and_going(60), *end, *last],
                             {"a.conf": ONE + TWO}, OFTEN)
        found.append([plain(r["answer"]) for r in scenario.records(trace, "get")])
    assert found[0] == found[1]
    assert '"test.a.one"' in found[0][0]


def test_memory(pytestconfig, tmp_path):
    """Alerts that are made and deleted leave nothing in memory: charts and nodes that come and go need as much without any alerts, and
    nobody still counts as a user of a text. The texts are long and different in each round, so that what is left counts. The database is a
    file, else its rows would be in memory too."""
    rules = [alert(f"long{number}", "calc: $value", *LEVELS, f"summary: {number} ${{label:device}}", f"info: {number} ${{label:device}}",
                   on="test.context", kind="template") for number in range(20)]
    steps = []
    for number in range(ROUNDS):
        labels, of_child = ({"device": f"{node}{number}".ljust(180, "x")} for node in ("a", "c"))
        steps += [chart(labels=labels), connect(), chart(node="child", labels=of_child), values(2, a=100, child__a=1000), alerts(),
                  alerts("options=summary"), *alarms(), data("&alerts=long*"),
                  free("test.a"), disconnect(), values(1)]
        # what is made only once is there after the first rounds
        if number in (ROUNDS // 5, ROUNDS - 1):
            steps.append({"do": "memory"})
    grown = []
    for name, text in ("without", ""), ("with", "".join(rules)):
        root = tmp_path / name
        root.mkdir()
        stream_conf(root)
        trace = outside.play(agent_of(pytestconfig), root, [{"do": "start", "file": 1}, *steps], {"a.conf": text},
                             OFTEN + "    in memory max health log entries = 10\n")
        first, last = scenario.records(trace, "memory")
        grown.append({name: last[name] - first[name] for name in ("bytes", "users_of_texts")})
    shown = sum('"long19"' in r["answer"] for r in scenario.records(trace, "get"))
    assert shown >= ROUNDS, "the alerts were not made each time"
    print("grown without and with alerts:", grown)
    without, with_alerts = grown
    # 40 alerts in each round: less than 40 bytes of each, and not one text in ten rounds
    assert with_alerts["bytes"] - without["bytes"] < ROUNDS * 40 * 40, grown
    assert abs(with_alerts["users_of_texts"] - without["users_of_texts"]) < ROUNDS / 10, grown
