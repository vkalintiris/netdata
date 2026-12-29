# SPDX-License-Identifier: GPL-3.0-or-later
"""What others get from the alerts of health.d: arguments of scripts, tables, answers of the API, messages to Netdata Cloud.

outside/NAME.txt has what an Agent with the alert engine in C gave (--update stores it from the --reference), so this is compared without a reference too.
"""

import re
import sqlite3
import uuid
from pathlib import Path

import pytest

import outside
from test_behaviors import START, alert, run
from test_reference_readers import PROTOTYPE, WINDOW, get

STORED = Path(__file__).parent / "outside"
OUTSIDE = "get", "cloud", "cloud_version", "entry", "notify"
CONFIG = outside.CONFIG
KNOWN = [{"do": "cloud", "what": what} for what in ("know", "online", "stream")]
DEFINITIONS = {"do": "cloud", "what": "configs"}
TREE = get(CONFIG, "action=tree&path=/health/alerts/prototypes")


def chart(id="test.a", context="test.context", node=None, dims=("value", "limit"), **more):
    return {"do": "chart", "id": id, "context": context, "dims": [{"id": d, "div": 10} for d in dims], **({"node": node} if node else {}), **more}


def values(seconds, **charts):
    """A run in which `node__chart` has this value; `test.a` is written `a`."""
    return {"do": "run", "n": seconds, "set": {":".join([*name.split("__")[:-1], "test." + name.split("__")[-1]]): {"value": value, "limit": 1000}
                                               for name, value in charts.items()}}


LEVELS = "every: 1s", "warn: $this > 5", "crit: $this > 50"


def messages(root):
    """Each kind of text in the arguments, each status, and scripts that fail. Their paths are relative, or each run had other hashes."""
    for name, text in {"killed": "#!/bin/sh\nkill -9 $$\n", "gone": "#!/none/of/these\n", "plain": "exit 7\n",
                       "input": "#!/bin/sh\nif read -r x; then exit 4; fi\nexit 5\n", "environment": "#!/bin/sh\nexport -p > $0.names\n"}.items():
        (root / name).write_text(text)
        (root / name).chmod(0o755)
    (root / "locked").write_text("#!/bin/sh\n")
    long = "a long text with ${label:device} " * 30
    rules = [
        alert("bare", "calc: $value", *LEVELS),
        alert("full", "calc: $value / 3", *LEVELS, "units: MiB/s", "class: Errors", "type: System", "component: Disk", "summary: S of ${label:device}",
              "info: Value 'of' \"${label:device}\", `id` $(id) $HOME \\n 100% \\\\ ; & | é"),
        alert("-dash", "calc: -$value", "every: 1s", "warn: $this < -5", "units: -", "info: -n"),
        alert("long", "calc: $value", *LEVELS, f"info: {long}", f"summary: {long}"),
        alert("longest", "calc: $value", "every: 1s", "crit: $this > 90", f"info: {long * 9}"),
        alert("nothing", "calc: ($value > 50) ? (nan) : ($value)", *LEVELS),
        alert("reminded", "calc: $value", *LEVELS, "repeat: warning 5s critical 3s"),
        alert("late", "calc: $value", *LEVELS, "delay: up 4s down 7s multiplier 2 max 20s"),
        alert("once", "calc: $value", *LEVELS, "options: no-clear-notification"),
        alert("percent", "calc: $value", *LEVELS, "units: %"), alert("seconds", "calc: $value * 1000", *LEVELS, "units: seconds"),
        alert("queried", "lookup: average -5s of value", *LEVELS), alert("other", "calc: $bare + $limit", *LEVELS),
        *(alert(f"runs_{name}", "calc: $value", *LEVELS, f"exec: {what}") for name, what in {
            **{name: f"./{name}" for name in ("killed", "gone", "plain", "input", "locked", "absent", "environment")}, "name": "true", "shell": "/bin/sh -c 'exit 9'"}.items()),
        *(alert(name, "calc: $value", *LEVELS).replace("sysadmin", to) for name, to in {"silent_one": "silent", "several": "a b  c", "odd": "o'dd"}.items()),
        alert("everywhere", "calc: $value", *LEVELS, on="test.context", kind="template"),
    ]
    steps = [chart(labels={"device": "sd a'b"}, units="KiB/s"), {"do": "node", "node": "child", "labels": {}}, chart(node="child", name="pretty"),
             values(10, a=10), values(10, a=100, child__a=70), values(10, a=1000), values(10, a=60, child__a=10), values(10, a=0),
             get("/api/v1/alarm_log", "after=1000000220"), get("/api/v1/alarms", "all")]
    return [steps], rules


def answers(root):
    """Alerts of each status on several charts and nodes, and all that can be asked about them."""
    rules = [alert("low", "calc: $value", *LEVELS, "units: %", "class: Utilization", "type: System", "component: CPU", "info: Low on ${label:device}",
                   on="test.disk", kind="template"),
             alert("level", "lookup: max -10s at -2s unaligned absolute of value,!x", *LEVELS, "host labels: role=*", "chart labels: device=!sdz *",
                   "delay: up 1s down 2m multiplier 1.5 max 1h", "repeat: warning 1h critical off", "green: 5", "red: 50", "options: no-clear-notification",
                   "summary: Level of ${label:device}", on="test.disk", kind="template"),
             alert("missing", "calc: $none", "every: 2s", "warn: $this > 1"), alert("empty", "lookup: average -5s of none", "every: 5s", "warn: $this > 1"),
             alert("number", "calc: $value * 2", "every: 5s"), alert("rare", "calc: $value", "every: 1h", "crit: $this > 1"),
             alert("off", "calc: $value", *LEVELS, "enabled: no")]
    asked = [get("/api/v1/alarms"), get("/api/v1/alarms", "all"), get("/api/v1/alarms", "active"), get("/api/v1/alarms_values", "all"),
             *(get("/api/v1/alarm_count", query) for query in ("", "status=RAISED", "status=WARNING", "status=CRITICAL", "status=CLEAR", "status=UNDEFINED", "status=UNINITIALIZED",
                                                               "status=REMOVED", "status=WARNING,CRITICAL", "context=test.disk", "context=test.disk,test.net&status=CLEAR", "context=none")),
             get("/api/v1/alarm_log"), get("/api/v1/alarm_log", "after=1700000020"), get("/api/v1/alarm_log", "chart=test.b"), get("/api/v1/alarm_log", "chart=none"),
             get("/api/v1/alarm_variables", "chart=test.a"), get("/api/v1/alarm_variables", "chart=none"), get("/api/v1/alarm_variables"),
             *(get("/api/v1/variable", f"chart=test.a&variable={name}") for name in ("value", "level", "test.disk.value", "none")),
             *(get("/api/v1/badge.svg", query) for query in ("chart=test.a&alarm=low", "chart=test.b&alarm=low&refresh=auto", "chart=test.c&alarm=low&refresh=7", "chart=test.a&alarm=missing",
                                                             "chart=test.a&alarm=none", "chart=test.a&alarm=low&label=text&units=x&precision=1&value_color=red", "chart=pretty.name&alarm=low")),
             get("/host/child/api/v1/alarms", "all"), get("/host/child/api/v1/alarm_count"), get("/host/child/api/v1/alarm_log"), get("/host/none/api/v1/alarms"),
             *(get("/api/v3/alerts", query) for query in (
                 "", "options=summary", "options=summary,values,instances", "options=summary,values,instances,minify,rfc3339", "options=instances,configurations,long-keys", "options=mcp", "options=mcp,instances",
                 "options=summary,values,instances&status=raised", "options=instances&status=critical,uninitialized", "options=summary&alert=l*", "options=summary&nodes=child",
                 "options=summary,instances&scope_nodes=child", "options=summary,instances&contexts=test.net", "options=summary&scope_contexts=none", "options=instances&cardinality_limit=2")),
             get("/api/v2/alerts", "options=summary,instances")]
    steps = [chart(context="test.disk", labels={"device": "sda"}, family="disk a"), chart("test.b", "test.disk", labels={"device": "sdb"}), chart("test.c", "test.net", name="pretty.name"),
             chart("test.d", "test.disk", labels={"device": "sdz"}), chart("test.never", "test.disk"), {"do": "node", "node": "child", "labels": {"role": "db"}},
             chart(context="test.disk", node="child", labels={"device": "nvme0"}), {"do": "variable", "chart": "test.a", "name": "size", "value": 12.5},
             {"do": "variable", "name": "active_processors", "value": 4}, values(30, a=10, b=100, c=1000, d=700, child__a=600),
             *asked, values(10, a=100, b=10, c=1000, child__a=0), {"do": "obsolete", "chart": "test.d"}, *asked[:17], {"do": "disconnect"}, *asked[:6]]
    return [steps], rules


def history(root):
    """The transitions of two starts of the Agent, by each filter, and the definitions behind them."""
    rules = [alert(name, f"calc: $value{more}", *LEVELS, f"class: {kind}", f"type: {type}", "component: Disk", "units: %", on=on, kind="template")
             for name, more, kind, type, on in (("one", "", "Errors", "System", "test.disk"), ("two", " * 2", "Latency", "Web Server", "test.disk"), ("three", " / 2", "Errors", "System", "test.net"))]
    rules += [alert("plain", "calc: $value", *LEVELS), alert("nan", "calc: ($value > 50) ? (nan) : ($value)", *LEVELS)]
    charts = [chart(context="test.disk"), chart("test.b", "test.net"), {"do": "node", "node": "child", "labels": {}}, chart(context="test.disk", node="child")]
    first = [*charts, values(20, a=10, b=10, child__a=10), values(20, a=100, b=700, child__a=700), values(20, a=10, b=700, child__a=100)]
    queries = ["", "last=2", "last=100", "last=100&options=minify", "last=100&options=configurations", "last=100&options=mcp", "last=5&options=rfc3339,long-keys",
               "last=100&f_alert=one,two", "last=100&f_status=CRITICAL", "last=100&f_status=RAISED", "last=100&f_status=CLEAR", "last=100&f_class=Errors", "last=100&f_type=System", "last=100&f_component=Disk",
               "last=100&f_role=sysadmin", "last=100&f_node=child", "last=100&f_instance=test.b", "last=100&f_context=test.net", "last=100&f_context=none", "last=100&nodes=child", "last=100&contexts=test.net",
               "last=100&alert=t*", "last=3&anchor_gi=1700000040000000", "last=100&before=1700000040"]
    second = [*charts, values(10, a=10, b=700, child__a=10), *(get("/api/v3/alert_transitions", f"{WINDOW}&{query}") for query in queries), get("/api/v3/alert_transitions"),
              get("/api/v2/alert_transitions", f"{WINDOW}&last=100"), get("/api/v1/alarm_log"), get("/api/v1/alarm_log", "after=1000000005"), by_id]
    return [first, second], rules


def by_id(root):
    """What the dashboard asks for one alert: its last transition, and the definition of then."""
    with sqlite3.connect(f"file:{root / 'state.db'}?mode=ro", uri=True) as db:
        transitions = [str(uuid.UUID(bytes=one)) for one, in db.execute("SELECT transition_id FROM health_log_detail ORDER BY rowid LIMIT 40")]
        hashes = [str(uuid.UUID(bytes=one)) for one, in db.execute("SELECT DISTINCT config_hash_id FROM health_log ORDER BY config_hash_id")]
    return [*(get("/api/v3/alert_transitions", f"transition={one}") for one in [*transitions[::7], "00000000-0000-4000-9000-000000000001", "none"]),
            get("/api/v3/alerts", f"options=instances&transition={transitions[-1]}"),
            *(get("/api/v3/alert_config", f"config={one}") for one in [*hashes, "00000000-0000-4000-9000-000000000001", "none"]), get("/api/v3/alert_config")]


def form(name, on="test.context", **more):
    """An alert as the configuration page sends it, with all members."""
    return {"format_version": 1, "name": name, "rules": [{"enabled": True, "type": "template", "config": {
        "match": {"on": on, "host_labels": "*", "instance_labels": "*"}, "summary": "", "info": "", "type": "System", "component": "Disk", "classification": "Errors",
        "value": {"database_lookup": {"after": 0, "before": 0, "time_group": "average", "time_group_condition": "=", "time_group_value": 0, "dims_group": "sum", "data_source": "samples",
                                      "options": [], "dimensions": ""}, "calculation": "$value * 2", "units": "%", "update_every": 1},
        "conditions": {"warning_condition": "$this > 5", "critical_condition": "$this > 50"},
        "action": {"options": [], "execute": "", "recipient": "", "delay": {"up": 0, "down": 0, "max": 0, "multiplier": 1}, "repeat": {"enabled": False, "warning": 0, "critical": 0}}, **more}}]}


def config(action, name=None, payload=None):
    """A request of the configuration page. The template has the name of a new alert beside its id."""
    id = PROTOTYPE + (f":{name}" if name and action != "add" else "")
    return get(CONFIG, f"action={action}&id={id}" + (f"&name={name}" if action in ("add", "userconfig") else ""), **({"payload": payload} if payload else {}))


def configuration(root):
    """Edits on the configuration page, what it shows and what Netdata Cloud is told after each, and after a restart."""
    whole = "alarm: one\n on: test.a\n calc: $value\n every: 1s\n warn: $this > 5\n to: sysadmin\n"
    rules = [whole, alert("two", "calc: $value", "every: 1s", "crit: $this > 5", on="test.context", kind="template"), alert("two", "calc: $value", "every: 2s", on="test.other", kind="template"),
             alert("off", "calc: $value", "every: 1s", "enabled: no")]

    def edit(*steps):
        for step in steps:
            yield from (step, values(3, a=100), TREE, get("/api/v1/alarms", "all"))

    text = outside.json.dumps
    silent = form("silent")
    silent["rules"][0]["enabled"] = False
    steps = [chart(), chart("test.b", "test.other"), *KNOWN, values(5, a=100, b=100), config("get", "one"), config("get", "two"), config("schema"), config("schema", "one"), config("userconfig", "one", text(form("one"))),
             *edit(config("update", "one", text(form("one"))), config("add", "new", text(form("new"))), config("add", "new", text(form("new"))), config("add", "one", text(form("one"))),
                   config("disable", "two"), config("enable", "two"), config("enable", "off"), config("update", "one", "{}"), config("update", "one", "not json"), config("update", "none", text(form("none"))),
                   config("add", "bad", text(form("bad", conditions={"warning_condition": "$this > (", "critical_condition": ""}))), config("add", "a/b c", text(form("a/b c"))),
                   config("disable", "new"), config("remove", "one"), config("remove", "new"), config("test", "one", text(form("one"))), config("restart", "two")),
             # a definition that Cloud has is not sent again
             config("update", "two", text(form("two"))), DEFINITIONS, config("update", "two", text(form("two"))), config("add", "new", text(form("new", info="again"))),
             config("add", "silent", text(silent)), config("disable", "silent"), config("enable", "silent"), {"do": "reload"}, values(3, a=100), get("/api/v1/alarms", "all"), config("get", "two")]
    after = [chart(), chart("test.b", "test.other"), *KNOWN, values(5, a=100, b=100), TREE, config("get", "two"), get("/api/v1/alarms", "all"),
             config("remove", "two"), config("update", "new", text(form("new", info="later"))), DEFINITIONS, values(3, a=100), get("/api/v1/alarms", "all")]
    return [steps, after], rules


def definitions(root):
    """Each kind of setting in the table of the definitions, for a rule of a file and for one of the configuration page."""
    lookups = ["countif(=5) -10s", "countif(!=5) -10s", "countif(>5) -10s", "countif(<-5.5) -10s", "countif(>=5) -10s", "countif(<=0) -10s", "countif(==gap) -10s", "countif -10s", "countif(>nan) -10s",
               "average -10s at -5s min of value", "average -10s max unaligned", "average -10s average absolute null2zero", "sum -1m min2max match-ids", "trimmed-mean5 -10s percentage of !x*,*",
               "percentile95 -10s anomaly-bit", "min -10s sum percentage anomaly-bit match-names", "ema -10s"]
    delays = ["up 5s", "down 1m", "max 1h", "multiplier 1.25", "up 1s down 2s multiplier 1.35 max 3s", "up 5s multiplier 0.04 max 7s", "multiplier 123456789"]
    repeats = ["off", "warning 5s", "critical 1h", "warning 1m critical 1d"]
    rules = [alert(f"{what}{number}", first, "every: 7s", "warn: $this > 5", *more) for what, all in (
        ("lookup", [(f"lookup: {lookup}",) for lookup in lookups]), ("delay", [("calc: 1", f"delay: {delay}") for delay in delays]), ("repeat", [("calc: 1", f"repeat: {repeat}") for repeat in repeats]))
             for number, (first, *more) in enumerate(all)]
    rules += [alert("everything", "lookup: max -1m at -1m min2max of a,b", "every: 1m", "calc: $this * 2", "warn: $this > 1", "crit: $this > 2", "units: °C", "class: C", "type: T", "component: O",
                    "summary: S é", "info: I\udcff", "host labels: a=b", "chart labels: c=d e=!f", "exec: other", "options: no-clear-notification", "green: 1", "red: 2", on="test.context", kind="template"),
              alert("least", "calc: 1", "every: 1s").replace("   to: sysadmin\n", "").replace("to: sysadmin", "")]
    # the page can leave out what a file cannot
    empty = form("empty", action={"options": [], "execute": "", "recipient": "", "delay": {"up": 0, "down": 0, "max": 0, "multiplier": 0}, "repeat": {"enabled": True, "warning": 0, "critical": 2147483647}})
    odd = form("odd", action={**empty["rules"][0]["config"]["action"], "delay": {"up": -5, "down": 7, "max": -1, "multiplier": -0.04}})
    full = form("full")
    full["rules"][0]["config"]["value"]["database_lookup"].update(after=-2147483648, before=-1, time_group="countif", time_group_condition="<=", time_group_value=1e300, dims_group="average",
                                                                 data_source="anomalies", options=["unaligned", "min", "percentage", "null2zero"], dimensions="x y")
    text = outside.json.dumps
    steps = [chart(), *KNOWN, values(3, a=100), config("add", "empty", text(empty)), config("add", "odd", text(odd)), config("add", "full", text(full)), values(3, a=100), DEFINITIONS, values(3, a=100)]
    return [steps, [chart(), values(1, a=1), by_hash]], rules


def by_hash(root):
    with sqlite3.connect(f"file:{root / 'state.db'}?mode=ro", uri=True) as db:
        hashes = [str(uuid.UUID(bytes=one)) for one, in db.execute("SELECT hash_id FROM alert_hash ORDER BY hash_id")]
    return [get("/api/v3/alert_config", f"config={one}") for one in hashes]


def cloud(root):
    """The bytes for Netdata Cloud: what is told at once, what waited, a snapshot, definitions, names that are not UTF-8."""
    rules = [alert("one", "calc: $value", *LEVELS, "units: %", "class: Errors", "type: System", "component: Disk", "info: I of ${label:device}", "summary: S"),
             alert("two", "lookup: average -5s of value", *LEVELS, "delay: up 2s down 3s multiplier 1.5 max 1m", "green: 1", "red: 2", on="test.context", kind="template"),
             alert("reminded", "calc: $value", *LEVELS, "repeat: warning 5m critical 3m"), alert("number", "calc: $value", "every: 1s"),
             alert("odd\udcff", "calc: $value", *LEVELS, "info: \udcfe text")]
    first = [chart(labels={"device": "sda"}), {"do": "node", "node": "child", "labels": {}}, chart(node="child"), values(10, a=10, child__a=10), *KNOWN,
             values(20, a=100, child__a=700), {"do": "cloud", "what": "configs"}, {"do": "cloud", "what": "version"}, {"do": "cloud", "what": "offline"}, values(20, a=10, child__a=100),
             {"do": "cloud", "what": "online"}, values(20, a=700, child__a=700), {"do": "cloud", "what": "check", "versions": [1, 2]}, values(700, a=10, child__a=700),
             {"do": "cloud", "what": "check"}, {"do": "cloud", "what": "version"}, {"do": "cloud", "what": "offline"}, values(5, a=700, child__a=10)]
    second = [chart(labels={"device": "sda"}), {"do": "node", "node": "child", "labels": {}}, chart(node="child"), values(10, a=10, child__a=10), *KNOWN, values(700, a=10, child__a=10),
              {"do": "cloud", "what": "check"}, values(5, a=10), {"do": "cloud", "what": "version"}]
    return [first, second], rules


def machine(root):
    """Answers with sizes and versions of this build, which only a reference can judge."""
    steps = [chart(labels={"device": "sda"}), chart("test.b", "test.net"), values(60, a=100, b=10), get("/api/v1/info"), get("/api/v1/charts"), get("/api/v1/chart", "chart=test.a"), get("/api/v1/allmetrics", "format=shell"),
             get("/api/v3/nodes"), get("/api/v3/contexts"), get("/api/v3/versions"), get("/api/v3/function", "function=netdata-streaming"),
             *(get(f"/api/v{version}/data", f"contexts=test.*&after=-30&points=3{more}") for version in (2, 3) for more in ("", "&alerts=one", "&alerts=*:WARNING", "&alerts=!*", "&options=jsonwrap,minify", "&options=jsonwrap,group-by-labels")),
             get("/api/v3/weights", "contexts=test.*&after=-30&method=value&alerts=one"), get("/api/v3/q", "q=test")]
    return [steps], [alert("one", "calc: $value", *LEVELS), alert("two", "calc: $value", *LEVELS, on="test.net", kind="template")]


# as in a real Agent: the history has a connection of its own only to a file
FILE = {"file": 1}


def left(program, root, engine, runs, rules, kinds=OUTSIDE, conf="", seen=None, begin=FILE):
    """What the runs of a scenario leave, one after the other. A step may be a function that makes steps when its run begins.
    A run may begin with a step `start`, which has only what it wants otherwise; begin: what all want. seen: a model of Netdata Cloud, which gets the messages of each run."""
    found = []
    for number, steps in enumerate(runs):
        asked = [one for step in steps for one in (step(root) if callable(step) else [step])]
        more = asked.pop(0) if asked and asked[0]["do"] == "start" else {}
        start = {"do": "start", "at": START + 100_000 * number, "labels": {"role": "parent"}, **begin, **({"restart": True} if number else {}), **more}
        trace = outside.play(Path(program).resolve(), root, [start, *asked], {"a.conf": "".join(rules)} if rules else {}, conf, engine=engine)
        found += outside.everything(trace, root, kinds)
        if seen:
            seen.play(trace)
    return found


def check(want, got, who):
    difference = outside.first_difference(want, got)
    if difference:
        pytest.fail(f"not as in {who}: {difference}", pytrace=False)


def check_all(config, name, play, short=lambda lines: lines):
    """play(program, name, engine) gives the lines of an Agent, which have to be those of the --reference and the stored ones. Without a name nothing is stored.
    short: makes less to store of the lines."""
    reference = config.getoption("--reference")
    stored = STORED / f"{name}.txt"
    got = play(config.getoption("--agent"), "rust", "rust")
    if reference:
        want = play(reference, "refc", "c")
        check(want, got, "the reference")
        if config.getoption("--update") and name:
            stored.write_text("".join(short(want)), errors="surrogateescape")
    if name:
        check(stored.read_text(errors="surrogateescape").splitlines(keepends=True), short(got), stored)


@pytest.mark.parametrize("case", [messages, answers, history, configuration, definitions, cloud, pytest.param(machine, marks=pytest.mark.reference)], ids=lambda case: case.__name__)
def test_outside(pytestconfig, tmp_path, case):
    agent, reference = (pytestconfig.getoption(name) for name in ("--agent", "--reference"))
    if not agent or (case is machine and not reference):
        pytest.skip("needs --agent, and --reference for some cases")

    def play(program, name, engine):
        root = tmp_path / name
        root.mkdir()
        found = left(program, root, engine, *case(root))
        if case is messages:
            found += sorted(name + "\n" for name in re.findall(r"^export \w+", (root / "environment.names").read_text(), re.MULTILINE))
        return found

    check_all(pytestconfig, "" if case is machine else case.__name__, play)
