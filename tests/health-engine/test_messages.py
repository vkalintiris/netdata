# SPDX-License-Identifier: GPL-3.0-or-later
"""The scripts that send the messages of both kinds of alerts: what they are told, when they start, and how they end.

Most cases are fixed ones that are compared as in test_outside.py. Those about time limits take real time, with steps `run` that have `real`:
elsewhere the clock stands still while a script runs.
"""

import json
import re
import sqlite3
import tempfile
import time
from pathlib import Path

import pytest

import outside
import scenario

from test_behaviors import START, alert
from test_outside import LEVELS, PROTOTYPE, chart, check_all, form, get

KINDS = "notify", "get", "alert_rule"
# The names of the arguments in alarm-notify.sh, and of the script itself.
ARGUMENTS = """recipient node id alert event when name chart status old_status value old_value source duration raised_for units info value_text old_value_text
    expression log warnings criticals warning_list critical_list class edit guid transition summary context component type script""".split()
# Each call has a file of its own, since many run at once.
RECORDER = "#!/bin/sh\nprintf '%s\\000' \"$@\" \"$0\" > ./tell.$$\n"
LONGEST = 8190  # bytes of an argument
ODD = "-- it's `a` \"b\" $HOME $(c) \\d %s\te\nf\x01\x7f\udcff \u00e4\u20ac ; & | < > * ? ~ ! # {} [] "
CASES = {}


class Case:
    """The runs of an Agent, one after the other in the same directory, and its files. stores: the arguments to store when there are very many messages,
    and then nothing else is stored."""

    def __init__(self, *runs, alerts="", rules=None, conf="", script=RECORDER, files=None, stores=(), start=None):
        self.stores, self.start = stores, start or {}
        self.runs, self.alerts, self.conf = runs, {"a.conf": alerts} if alerts else {}, conf
        self.rules = {"a.yaml": json.dumps({"groups": [{"name": "all", "interval": "1s", "rules": rules}]}, ensure_ascii=False).replace("\x7f", "\\x7f")} if rules else {}
        self.files = {"tell": script, **(files or {})}


def case(make):
    CASES[make.__name__] = make
    return make


def write(root, files):
    for name, text in files.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        path.chmod(0o755 if text.startswith("#!") else 0o644)


def left(program, root, engine, case, kinds=KINDS, first=0):
    """What the runs leave, one after the other. first: the number of the first one, when there were others in this directory."""
    found = []
    write(root, case.files)
    for number, steps in enumerate(case.runs, first):
        for told_before in root.glob("tell.*"):
            told_before.unlink()
        start = {"do": "start", "save": True, "at": START + 100_000 * number, "labels": {"role": "parent"}, **({"restart": True} if number else {}), **case.start}
        # the path of the script is relative, or it would be another text in each run; but an Agent whose directories exist goes into one of them
        script = f"{root}/tell" if number else "./tell"
        conf = f"\n[registry]\n    registry hostname = parent\n[health]\n    postpone alarms during hibernation for = 0\n    script to execute on alarm = {script}\n{case.conf}\n"
        trace = scenario.play(Path(program).resolve(), root, [start, *steps], case.alerts, conf, engine=engine, rules=case.rules)
        # the alerts of alerts.d begin with a random number above all others
        new = sorted({call["alert"] for call in calls(root) if int(call["alert"]) >= 1 << 31})
        numbers = {number: f"new{place}" for place, number in enumerate(new)}
        found += [re.sub(r"\b[234]\d{9}\b", lambda m: numbers.get(m[0], m[0]), line) for line in outside.everything(trace, root, kinds)]
        found.append(f"started {json.dumps(started(root))}\n")
    return found


def calls(root):
    """What each script was told, by the names of the arguments, in the order in which they started: a later process has a higher number, until these begin again."""
    of = {int(path.suffix[1:]): path.read_bytes().decode("latin-1").split("\0") for path in root.glob("tell.*")}
    middle = (max(of, default=0) + min(of, default=0)) / 2
    has_begun_again = max(of, default=0) - min(of, default=0) > 1_000_000
    return [dict(zip(ARGUMENTS, of[number])) for number in sorted(of, key=lambda number: (has_begun_again and number < middle, number))]


def started(root):
    return [(call["name"], call["node"], call["status"]) for call in calls(root)]


def short(case, lines):
    """What is stored of the lines. A text that comes very often in a row is there once, with its number."""
    if case.stores:
        messages = (json.loads(line.removeprefix("told ")) for line in lines if line.startswith("told "))
        lines = [json.dumps([call[ARGUMENTS.index(name)] for name in case.stores]) + "\n" for call in messages]
    return [re.sub(r"(.{1,24}?)\1{99,}", lambda m: f"<{len(m[0]) // len(m[1])} x {m[1]}>", line) for line in lines]


def run(seconds, real=False, **charts):
    """A run in which the chart `test.a`, or `child__a` of a child, has this value, or these for its dimensions."""
    ids = {":".join([*name.split("__")[:-1], "test." + name.split("__")[-1]]): name for name in charts}
    return {"do": "run", "n": seconds, **({"real": 1} if real else {}),
            "set": {id: charts[name] if isinstance(charts[name], dict) else {"value": charts[name]} for id, name in ids.items()}}


def variable(name, value):
    return {"do": "variable", "chart": "test.a", "name": name, "value": value}


def made(name, **more):
    """An alert that the configuration page makes: its texts can be anything."""
    one = form(name)
    config = one["rules"][0]["config"]
    for key, value in more.items():
        next(part for part in (config, *config.values()) if isinstance(part, dict) and key in part)[key] = value
    return get(outside.CONFIG, f"action=add&id={PROTOTYPE}&name={name}", payload=json.dumps(one, ensure_ascii=False))


VALUE = 'max(test_context{netdata_dimension_name="value"})'


def rule(name, expr=VALUE, **more):
    """An alert of alerts.d with the levels of the others."""
    return {"alert": name, "expr": expr, "warning": {"above": 5}, "critical": {"above": 50}, **more}


FIELDS = "summary", "info", "type", "component", "classification", "units", "recipient"


@case
def texts():
    """Odd characters in each text, and in values of labels."""
    steps = [chart(labels={"device": "it's $5 `x`"}), {"do": "node", "node": "it's `a` child", "labels": {}}, chart(node="it's `a` child"),
             *(made(f"odd_{field}", **{field: ODD}) for field in FIELDS), made("zero", info="before\0after"), made("dashes", **dict.fromkeys(FIELDS, "---")), made("nothing"),
             made("odd_expression", warning_condition="$this > 5 || ${it's `a` $name} > 1"), made("label", info="of ${label:device}", summary="${label:device}"),
             run(10, a=100, **{"it's `a` child__a": 100}), run(3, a=1)]
    return Case(steps, alerts=alert("odd_script", "calc: $value", *LEVELS, "exec: ./it's `a` $script") + alert("-it's `a` $name\udcff", "calc: $value", *LEVELS, on="test.a"),
                files={"it s 'a' _script": RECORDER})


@case
def long_texts():
    """The longest text that fits, a longer one, and quotes, which need more space, at the end. A message with a text that does not fit is not sent, and later neither is its end."""
    fits, too_long = "a" * LONGEST, "a" * (LONGEST + 1)
    quotes = {"quote_fits": "a" * (LONGEST - 4) + "'", "quote_too_long": "a" * (LONGEST - 3) + "`", "quotes_fit": "'" * (LONGEST // 4), "quotes_too_long": "'" * (LONGEST // 4 + 1),
              "two_bytes": "\u00e4" * (LONGEST // 2), "dashes_fit": "-" * 100 + fits}
    sum = "$this > 5" + " + 0" * 2100
    steps = [chart(), *(made(f"{field}_{name}", **{field: text}) for field in FIELDS for name, text in (("fits", fits), ("too_long", too_long))),
             *(made(name, info=text) for name, text in quotes.items()), made("expression_too_long", warning_condition=sum), made("log_too_long", warning_condition=" + ".join(["$value"] * 600) + " > 5"),
             run(10, a=100), run(3, a=1), run(3, a=1000)]
    return Case(steps)


@case
def longest_command():
    """All texts together: a command of some 90,000 bytes."""
    return Case([chart(), made("all", **dict.fromkeys(FIELDS, "'" * (LONGEST // 4)), warning_condition="$this > 5" + " + 0" * 1900), made("other"), run(10, a=100), run(3, a=1)])


VALUES = [0, 1e-9, 0.00001234, 0.00095, 0.00995, 0.0999, 0.125, 0.5, 0.999, 1, 1.005, 2.5, 9.996, 10, 10.04, 59.9, 60, 99.95, 119, 999.96, 1000, 1439, 1440, 2999.5, 3600, 86399, 86400,
          90061.7, 172800, 123456789.5, 1e15, 1.8446744073709551e19, 1.9e19, 1e60, 1e97, 1e98, 1e99, 1e120, 1e300, float("inf"), float("nan")]
UNITS = "", "%", "KiB/s", "\u00b0C", "0x", "seconds", "seconds ago", "minutes", "minutes ago", "hours", "hours ago", "on/off", "empty", "percentage"
OTHER_UNITS = "on-off", "onoff", "up/down", "up-down", "updown", "ok/error", "ok-error", "okerror", "ok/failed", "ok-failed", "okfailed", "null", "percent", "pcent", "Seconds", "u" * 97, "\u00e4" * 60
TEXTS_OF_VALUES = "name", "status", "value", "old_value", "value_text", "old_value_text"


@case
def values():
    """The values as numbers and as texts, with each unit that has a form of its own."""
    def calculated(name, units):
        return made(name, calculation="$size", units=units, warning_condition="$turn == 1", critical_condition="$turn == 2")

    def seen(values, start=0):
        for at, value in enumerate(values, start):
            yield from (variable("size", value), variable("turn", at % 2 + 1), run(1, a=1))

    first = [chart(units="own/s"), variable("size", 1), variable("turn", 0), *(calculated(f"unit_{number}", one) for number, one in enumerate(UNITS)), run(10, a=1),
             *seen(VALUES), *seen([-value for value in VALUES[1:-1]], 1)]
    return Case(first, stores=TEXTS_OF_VALUES)


@case
def other_units():
    def seen(values):
        for at, value in enumerate(values):
            yield from (variable("size", value), variable("turn", at % 2 + 1), run(1, a=1))

    return Case([chart(), variable("size", 1), variable("turn", 0),
                 *(made(f"unit_{number}", calculation="$size", units=one, warning_condition="$turn == 1", critical_condition="$turn == 2") for number, one in enumerate(OTHER_UNITS)),
                 run(10, a=1), *seen([0, 1, -1, 1234.5, float("nan")])], stores=TEXTS_OF_VALUES)


@case
def times():
    """Durations: longer than 32 bits, and a clock that goes back."""
    def suspend(seconds):
        return {"do": "suspend", "seconds": seconds}

    return Case([chart(), run(30, a=100), run(5, a=1), suspend(-4), run(20, a=100), suspend(5_000_000_000), run(20, a=1), run(20, a=1000)],
                alerts=alert("one", "calc: $value", *LEVELS) + alert("reminded", "calc: $value", *LEVELS, "repeat: warning 10s critical 5s") + alert("late", "calc: $value", *LEVELS, "delay: up 3s down 5s"))


LISTS = "name", "node", "status", "warnings", "criticals", "warning_list", "critical_list"


def names_for(list_length, prefix, count=100):
    """Names of alerts whose list `name=1700000010,...` has this many bytes."""
    total = list_length - (count - 1) - count * len("=1700000010")
    lengths = [total // count] * (count - 1) + [total - total // count * (count - 1)]
    return [f"{prefix}{number:03}".ljust(length, "x") for number, length in enumerate(lengths)]


@case
def lists():
    """The other raised alerts of the node: none, one, as many as fit exactly, one byte more, very many. Nobody is told of these others."""
    steps = [{"do": "silence", "query": "cmd=SILENCE&alarm=many*"}, chart(), *({"do": "node", "node": node, "labels": {"list": node}} for node in ("exact", "more")),
             *(chart(node=node) for node in ("exact", "more")), run(10, a=10, exact__a=10, more__a=10)]
    alerts = "".join(alert(name, "calc: $value", "every: 1s", condition, f"host labels: list={node}") for node, more in (("exact", 0), ("more", 1))
                     for names, condition in ((names_for(LONGEST + more, f"many_{node}_w"), "warn: $this > 50"), (names_for(LONGEST + more, f"many_{node}_c"), "crit: $this > 50")) for name in names)
    alerts += "".join(alert(f"many_{number}", "calc: $value", "every: 1s", "warn: $this > 50" if number % 3 else "crit: $this > 50", "host labels: role=parent") for number in range(1500))
    alerts += alert("told", "calc: $value", "every: 1s", "warn: $this > 1000 AND $this < 2000", "crit: $this >= 2000") + alert("first", "calc: $value", "every: 1s", "warn: $this > 5")
    return Case([*steps, *(run(2, a=value, exact__a=value, more__a=value) for value in (60, 11000, 25000, 60, 10))], alerts=alerts, stores=LISTS)


@case
def settings():
    """What netdata.conf says, and what an alert says itself."""
    def without(name, *lines):
        return "\n".join([f"alarm: {name}", "on: test.a", "calc: $value", *LEVELS, *lines, "", ""])

    return Case([chart(), made("unsaid", recipient=""), run(10, a=100), run(3, a=1)], conf="    use summary for notifications = no\n    script to execute on alarm = ./it's `the` $script -x", files={"it's 'the' _script -x": RECORDER, "own": RECORDER},
                alerts=without("nobody") + without("silent", "to: silent") + without("several", "to: one  two,three") + without("own", "exec: ./own", "to: me", "summary: a summary", "info: an info") + without("same", "exec: ./it's `the` $script -x"),
                rules=[rule("nobody_new"), rule("silent_new", notify="silent"), rule("several_new", notify="one  two,three", annotations={"summary": "a summary", "description": "an info"})])


@case
def places():
    """Where an alert is from, and the command that edits it: files of the user and of the stock, odd names, the configuration page."""
    def one(name):
        return alert(name, "calc: $value", *LEVELS)

    files = {"health.d/below/b.conf": one("below"), "health.d/a@b.conf": "\n" + one("at"), "health.d/it's $a `name`.conf": one("quotes"), "health.d/line=7,x.conf": "\n\n" + one("line"),
             "stock.d/s.conf": one("stock") + one("both"), "health.d/both.conf": one("both"), "alerts.d/below/b.yaml": json.dumps({"groups": [{"name": "below", "interval": "1s", "rules": [rule("below_new")]}]})}
    change = {"expr": VALUE, "warning": {"is": "above", "limit": 5}, "every": "1s"}
    return Case([chart(), made("page"), get(outside.CONFIG, f"action=update&id={PROTOTYPE}:stock", payload=json.dumps(form("stock", info="changed"))), get(outside.CONFIG, "action=add&id=health:alert:rule&name=page_new", payload=json.dumps(change)),
                 run(10, a=100), run(3, a=1)], files=files, alerts=one("plain"), rules=[rule("plain_new")])


@case
def texts_new():
    """The same for alerts.d. A file of these is UTF-8, and a quote and a backslash become others there, since the stock script writes texts into JSON as they are."""
    odd = ODD.replace("\udcff", "")
    texts = {"summary": {"annotations": {"summary": odd}}, "info": {"annotations": {"description": odd}}, "type": {"labels": {"type": odd}}, "component": {"labels": {"component": odd}},
             "class": {"labels": {"class": odd}}, "unit": {"unit": odd}, "recipient": {"notify": odd}, "label": {"labels": {"more": odd}, "annotations": {"summary": "{{ $labels.more }} {{ $value }}"}},
             "expression": {"expr": VALUE.replace("}", ', netdata_dimension_id!="it\'s `$5` \\\\ "}')}, "dashes": {"unit": "--", "notify": "---", "annotations": {"summary": "--s", "description": "--d"}}}
    return Case([chart(), {"do": "node", "node": "it's `a` child", "labels": {}}, chart(node="it's `a` child"), run(10, a=100, **{"it's `a` child__a": 100}), run(3, a=1)],
                rules=[*(rule(f"odd_{name}", **more) for name, more in texts.items()), rule("by_node", f"{VALUE[:3]} by (netdata_host_id, netdata_host_name) {VALUE[3:]}")])


@case
def long_texts_new():
    """A text that does not fit is cut, never in the middle of a character."""
    texts = {"fits": "a" * LONGEST, "too_long": "a" * (LONGEST + 1), "quote_fits": "a" * (LONGEST - 4) + "'", "quote_too_long": "a" * (LONGEST - 3) + '"', "quotes": "`" * LONGEST,
             "cut_in_two_bytes": "a" + "\u00e4" * LONGEST, "cut_in_three_bytes": "aa" + "\u20ac" * LONGEST, "cut_in_four_bytes": "a" + "\U0001f534" * LONGEST, "dashes": "-" * 100 + "a" * LONGEST}
    rules = [rule(name, annotations={"summary": text, "description": text}) for name, text in texts.items()]
    rules.append(rule("all", notify="'" * LONGEST, unit="'" * LONGEST, labels=dict.fromkeys(("class", "type", "component", "more"), "'" * LONGEST), annotations=dict.fromkeys(("summary", "description"), "'" * LONGEST)))
    return Case([chart(), run(10, a=100), run(3, a=1)], rules=rules)


@case
def values_new():
    """Values with some units, and then nothing."""
    above = f"({VALUE} > bool 5)"
    rules = [rule(f"unit_{unit}_{number}", f"{above} * {value!r}", unit=one, critical=None, warning={"above": 0} if value > 0 else {"below": 0})
             for unit, one in enumerate(("", "seconds", "\u00b0C")) for number, value in enumerate(sign * value for sign in (1, -1) for value in VALUES[3:-1:4])]
    rules = [{key: value for key, value in one.items() if value is not None} for one in rules]
    rules = json.loads(json.dumps(rules).replace("* inf", "* Inf").replace("* -inf", "* -Inf"))
    return Case([chart(), run(20, a=100), run(90, a=1), get("/api/v1/alarm_log")], rules=rules, stores=TEXTS_OF_VALUES)


@case
def missing_new():
    """Data that ends, and a value that comes again after that."""
    b = chart("test.b", "test.other")
    return Case([b, run(5, b=100), {"do": "run", "n": 420}, run(5, b=700), run(5, b=1)], rules=[rule("missing", VALUE.replace("context", "other"), unit="%", no_data={"critical": "1m"})])


@case
def silenced_new():
    """People hear of the change since they were told last, not of the last one."""
    silence, reset = ({"do": "silence", "query": f"cmd={command}"} for command in ("SILENCE ALL", "RESET"))
    return Case([chart(), run(10, a=1), silence, run(3, a=100), run(3, a=1000), reset, run(3, a=1000), silence, run(3, a=100), run(3, a=2000), reset, run(3, a=100), run(3, a=1)], rules=[rule("silenced")])


@case
def lists_new():
    """The lists of alerts.d have its own alerts only. One that does not fit is cut like any other text."""
    names = lambda length, prefix: names_for(length, prefix)
    rules = [rule(name, critical=None, warning={"above": 50}) for name in names(LONGEST, "many_exact")] + [rule(name, warning={"above": 1e9}) for name in names(LONGEST + 1, "many_more")]
    rules = [{key: value for key, value in one.items() if value is not None} for one in rules]
    steps = [{"do": "silence", "query": "cmd=SILENCE&alarm=many*"}, chart(), run(10, a=10), run(2, a=60), run(2, a=11000), run(2, a=60)]
    return Case(steps, alerts=alert("old", "calc: $value", *LEVELS), rules=[*rules, rule("told", warning={"above": 1000}, critical={"above": 2000}), rule("first")], stores=LISTS)


ENDS = """#!/bin/sh
printf '%s\\000' "$@" "$0" > ./tell.$$
[ "$9" != CLEAR ] || exit 0
case "${7%_new}" in
    code_*) code=${7#code_}; exit "${code%_new}" ;;
    signal_*) name=${7#signal_}; kill -"${name%_new}" $$ ;;
    prints_slowly) i=0; while [ $i -lt 600 ]; do echo one; sleep 0.05; i=$((i + 1)); done; exit 3 ;;
    prints_much) i=0; while [ $i -lt 20000 ]; do echo 0123456789; i=$((i + 1)); done; exit 3 ;;
    closes) exec <&- >&- 2>&-; exit 4 ;;
    leaves_a_child) sleep 3 & exit 5 ;;
    reads) if read -r x; then exit 6; else exit 7; fi ;;
    complains) echo "some error" >&2; exit 8 ;;
esac
"""
# not HUP and INT: a test that runs in the background can have them ignored, and so have its scripts
NAMES = [*(f"code_{code}" for code in (0, 1, 2, 126, 127, 128, 129, 200, 255)), *(f"signal_{name}" for name in ("KILL", "TERM", "PIPE", "SEGV", "ABRT", "USR1")),
         "prints_slowly", "prints_much", "closes", "leaves_a_child", "reads", "complains"]


@case
def ends():
    """How scripts end: the code in the tables and in the answers of the API, and the flags. The Agent closes the output of a script when it begins to wait for it, so one that
    still prints then dies of it, and that counts as a success."""
    after = get("/api/v3/alert_transitions", "after=-864000&last=200")
    return Case([chart(), run(12, a=100), run(3, a=1), after, get("/api/v1/alarm_log")], alerts="".join(alert(name, "calc: $value", *LEVELS) for name in NAMES),
                rules=[rule(name + "_new") for name in NAMES], script=ENDS)


@case
def no_script():
    """A script that is not there, a directory, and a file that nobody may execute. Their messages count as sent."""
    return Case([chart(), run(10, a=100), run(3, a=1), run(3, a=100), run(3, a=1)], conf="    script to execute on alarm = ./none", files={"text": "a text"},
                alerts=alert("one", "calc: $value", *LEVELS) + alert("directory", "calc: $value", *LEVELS, "exec: ./etc") + alert("file", "calc: $value", *LEVELS, "exec: ./text"), rules=[rule("one_new")])


@pytest.mark.parametrize("name", [pytest.param(name, marks=[pytest.mark.rules] if find().rules else []) for name, find in CASES.items()])
def test_messages(pytestconfig, tmp_path, name):
    if not pytestconfig.getoption("--agent"):
        pytest.skip("needs --agent")

    case = CASES[name]()

    def play(program, place, engine):
        root = tmp_path / place
        root.mkdir()
        return left(program, root, engine, case)

    check_all(pytestconfig, f"messages_{name}", play, lambda lines: short(case, lines))


@pytest.mark.rules
def test_no_process(pytestconfig, tmp_path):
    """The Agent cannot start any process, since the first script kills the server that does it. A message of health.d counts as sent. One of alerts.d is tried again, after longer and longer
    pauses, and arrives after a restart."""
    script = RECORDER.replace("\n", '\ncd "${0%/*}"\n', 1) + '[ "$7 $9" != "ends_all WARNING" ] || kill -KILL $PPID\n'
    alerts = alert("ends_all", "calc: $value", "every: 1s", "warn: $this > 5 AND $this < 20") + alert("later", "calc: $value", "every: 1s", "warn: $this > 500")
    high = rule("later_new", warning={"above": 500}, critical={"above": 5000})

    def play(program, place, engine):
        root = tmp_path / place
        root.mkdir()
        found = left(program, root, engine, Case([chart(), run(10, a=1), run(2, a=100), run(150, a=10000), HISTORY], alerts=alerts, rules=[high], script=script))
        with open(root / "agent.log", encoding="utf-8", errors="replace") as log:
            found += [f"{line.split()[0]} cannot start\n" for line in log if "ALERT RULES: cannot start" in line]
        again = Case([chart(), run(12, a=10000), HISTORY], alerts=alerts, rules=[high], script=script)
        return found + left(program, root, engine, again, first=1)

    check_all(pytestconfig, "messages_no_process", play)


NOTIFY = Path(__file__).resolve().parents[2] / "src/health/notifications/alarm-notify.sh.in"
METHODS = re.search(r'^method_names="\n(.*?)"', NOTIFY.read_text(), re.M | re.S)[1].split()
# Only the custom sender is on, and it writes into a file. No other can send anything, also by mistake.
ONLY_CUSTOM = "".join(f'SEND_{method.upper()}="{"YES" if method == "custom" else "NO"}"\n' for method in [*METHODS, "kafka"]) + """
curl=/bin/false
sendmail=/bin/false
DEFAULT_RECIPIENT_CUSTOM="anyone"
role_recipients_custom[sysadmin]="me you"
role_recipients_custom[dba]="often seldom|critical"
custom_sender() {
    printf '%s\\n' "to=${1}" "host=${host}" "id=${unique_id} ${alarm_id} ${event_id}" "when=${when} ${date_utc}" "name=${name}" "chart=${chart}" "status=${old_status} ${status}" "value=${old_value} ${value}" \\
        "alarm=${alarm}" "message=${status_message}" "severity=${severity}" "raised=${raised_for}" "duration=${duration_txt} ${non_clear_duration_txt}" "info=${info}" "summary=${summary}" "texts=${old_value_string} ${value_string}" \\
        "lists=${total_warnings} ${total_critical} ${total_warn_alarms} ${total_crit_alarms}" "class=${classification} ${component} ${type}" "context=${context}" "edit=${edit_command_line}" "expression=${calc_expression} ${calc_param_values}" >> "./custom.${unique_id}"
    sent=$((sent + 1))
}
"""


def test_the_stock_script(pytestconfig, tmp_path):
    """alarm-notify.sh, started by the Agent, understands what it is given."""
    texts = ["summary: it's `a` \"summary\" of $x \u00e4", "info: an \"info\", 50% <b>", "class: Errors", "component: Disk", "type: System"]
    alerts = alert("one", "calc: $value", *LEVELS, *texts) + alert("nobody", "calc: $value", *LEVELS).replace("to: sysadmin", "to: silent")
    alerts += alert("reminded", "calc: $value", *LEVELS, "repeat: warning 60s critical 60s", "units: %").replace("to: sysadmin", "to: other")
    alerts += alert("filtered", "calc: $value", *LEVELS).replace("to: sysadmin", "to: dba")

    def play(program, place, engine):
        root = tmp_path / place
        root.mkdir()
        script = re.sub(r"@\w+_POST@", str(root), NOTIFY.read_text())
        found = left(program, root, engine, Case([chart(), run(10, a=100), run(5, a=1000), run(65, a=1000), run(5, a=1)], alerts=alerts, script=script, files={"health_alarm_notify.conf": ONLY_CUSTOM}), ("notify",))
        for told in sorted(root.glob("custom.*")):
            found += [f"custom {line}\n" for line in told.read_text().replace(str(root), "ROOT").splitlines()]
        return found

    check_all(pytestconfig, "messages_stock_script", play)


# ----------------------------------------------------------------------------
# scripts that take time

# Notes when it starts, that it still runs, that it is told to end, and that it ends by itself. The name of the alert says what it does. None runs for ever, also when nobody
# stops it.
TIMED = """#!/bin/sh
cd "${0%/*}"
printf '%s\\000' "$@" "$0" > ./tell.$$
[ "$9" != CLEAR ] || exit 0
note() { echo "$1 $(date +%s.%N)" >> "./time.$$"; }
goes_on() { until=$(($(date +%s%N) + $1 * 1000000)); while [ "$(date +%s%N)" -lt $until ]; do sleep 0.1; note runs; done; }
printf 'name %s\nnode %s\nstatus %s\n' "$7" "$2" "$9" >> "./time.$$"
note starts
case "$7" in
    deaf*) trap '' TERM; goes_on 12000 ;;
    tidy*) trap 'note told; exit 0' TERM; goes_on 12000 ;;
    parent*) (goes_on 5000; note child) & wait ;;
    slow*) goes_on 2500 ;;
    short*) goes_on 300 ;;
    once*) [ -e "./seen.$7" ] && exit 0; : > "./seen.$7"; trap 'note told; exit 0' TERM; goes_on 12000 ;;
esac
note ends
exit 3
"""
KILLED = re.compile(r'level=(\w+) .*msg="(HEALTH: alert notification .*|ALERT RULES: the notification script .*)"$')


class Script:
    def __init__(self, text):
        self.name, self.starts, self.runs, self.told, self.ends, self.child = "", 0, 0, None, None, None
        for line in text.splitlines():
            what, value = line.split(" ", 1)
            setattr(self, what, value if what in ("name", "node", "status") else float(value))


def texts(root):
    return [path.read_text() for path in root.glob("time.*")]


def scripts(root):
    """The scripts by the names of their alerts, with their times."""
    return {one.name: one for one in map(Script, texts(root))}


def wait_for(found):
    """What a script leaves may come after the end of the Agent."""
    until = time.monotonic() + 10
    while not (value := found()) and time.monotonic() < until:
        time.sleep(0.05)
    assert value
    return value


def killed(root):
    """What the log says about scripts that were stopped."""
    with open(root / "agent.log", encoding="utf-8", errors="replace") as log:
        return [(found[1], re.sub(r"pid \d+", "pid N", found[2])) for line in log if (found := KILLED.search(line))]


def transitions(root):
    """Those of both kinds, in the last answer of the Agent."""
    with open(root / "trace.jsonl", encoding="utf-8") as trace:
        return [json.loads(record["answer"]) for record in map(json.loads, trace) if record["r"] == "get"][-1]["transitions"]


def codes(root):
    """The exit code and flags of each message, by the name of the alert and the status."""
    found = {}
    for one in transitions(root):
        found[one["alert"], one["new"]["status"]] = one["notification"]["exec_code"], sorted(flag for flag in one["notification"]["flags"] if flag.startswith("EXEC"))
    return found


@pytest.fixture
def timed(pytestconfig):
    """Plays a case with real time on the Agent, and on the reference too, whose files `then` has to accept as well, unless C does it in another way (`is_new`). The files are in
    memory where that is possible: a busy disk stops the scripts and the Agent for seconds."""
    agent, reference = (pytestconfig.getoption(name) for name in ("--agent", "--reference"))
    if not agent:
        pytest.skip("needs --agent")

    def go(case, then, is_new=False):
        for program, engine in ((reference, "c"), (agent, "rust")) if reference and not is_new else ((agent, "rust"),):
            # a script that outlives the Agent may still write there
            with tempfile.TemporaryDirectory(dir=MEMORY if MEMORY.is_dir() else None, ignore_cleanup_errors=True) as directory:
                root = Path(directory)
                left(program, root, engine, case)
                then(root)

    return go


MEMORY = Path("/dev/shm")
HISTORY = get("/api/v3/alert_transitions", "after=-864000&last=200")
RAISED, FAILED = ["EXEC_RUN"], ["EXEC_FAILED", "EXEC_RUN"]


def olds(*names):
    """Alerts of health.d; the last one is the first whose script starts."""
    return "".join(alert(name, "calc: $value", *LEVELS) for name in names)


def test_time_limit(timed):
    """health.d: the limit of each script begins with its start. The late ones are stopped together. A script that does not end when it is told to is killed after 2 seconds; what it started
    lives on. The code is always 128."""
    def then(root):
        s = wait_for(lambda: scripts(root)["parent"].child and scripts(root))
        assert 2 <= s["tidy"].told - s["tidy"].starts < 3.5
        assert 5 <= s["parent"].child - s["parent"].starts < 6.5 and s["parent"].ends is None
        assert 3.7 < s["deaf"].runs - s["deaf"].starts < 6 and s["deaf"].ends is None
        assert codes(root) == {**{(name, "WARNING"): (128, FAILED) for name in ("tidy", "deaf", "parent")}, ("quick", "WARNING"): (3, FAILED),
                               **{(name, "CLEAR"): (0, RAISED) for name in ("tidy", "deaf", "parent", "quick")}}
        assert sorted(killed(root)) == [("error", f"HEALTH: alert notification '{name}' (pid N) is still running past its execution timeout - killing it") for name in ("deaf", "parent", "tidy")]

    timed(Case([chart(), run(9, a=100), run(8, real=True, a=100), run(3, a=1), HISTORY], alerts=olds("quick", "deaf", "parent", "tidy"), script=TIMED, conf="    notification execution timeout = 2"), then, is_new=True)


@pytest.mark.rules
def test_time_limit_new(timed):
    """alerts.d: the limit of each script begins with its start."""
    def then(root):
        s = scripts(root)
        for name in ("tidy_1", "tidy_2", "tidy_3"):
            assert 1 <= s[name].told - s[name].starts < 2.9
        assert 2.9 < s["deaf"].runs - s["deaf"].starts < 5.5 and s["deaf"].ends is None
        names = ("tidy_1", "tidy_2", "tidy_3", "deaf")
        assert codes(root) == {**{(name, "WARNING"): (128, FAILED) for name in names}, ("quick", "WARNING"): (3, FAILED), **{(name, "CLEAR"): (0, RAISED) for name in (*names, "quick")}}
        assert sorted(killed(root)) == sorted(("error", f"ALERT RULES: the notification script of the alert '{name}' is stopped, because it takes too long") for name in names)

    timed(Case([chart(), run(1, real=True, a=100), run(3, real=True, a=100), run(3, a=1), HISTORY], rules=[rule(name) for name in ("tidy_1", "tidy_2", "tidy_3", "deaf", "quick")], script=TIMED,
               conf="    notification execution timeout = 1"), then)


@pytest.mark.parametrize("limit", ["0", "-5"])
@pytest.mark.rules
def test_no_time_limit(timed, limit):
    """0 and less is no limit."""
    def then(root):
        s = scripts(root)
        assert {name: one.ends - one.starts > 2.3 for name, one in s.items()} == {"slow": True, "slow_new": True}
        assert {key: code for key, code in codes(root).items() if key[1] == "WARNING"} == {("slow", "WARNING"): (3, FAILED), ("slow_new", "WARNING"): (3, FAILED)}
        assert killed(root) == []

    timed(Case([chart(), run(9, a=1), run(4, real=True, a=100), run(3, a=1), HISTORY], alerts=olds("slow"), rules=[rule("slow_new")], script=TIMED, conf=f"    notification execution timeout = {limit}"), then)


def together(some):
    """The most scripts that ran at the same time."""
    return max(sum(other.starts <= one.starts < other.ends for other in some) for one in some)


@pytest.mark.rules
def test_at_once(timed):
    """In one pass all scripts of health.d run together, those of two nodes too. Of alerts.d 8 do."""
    def then(root):
        s = scripts(root)
        new = [one for name, one in s.items() if name.endswith("new")]
        old = [one for name, one in s.items() if not name.endswith("new")]
        assert (len(old), len(new)) == (24, 20)
        assert together(old) == 24 and together(new) == 8
        assert {one.name for one in sorted(new, key=lambda one: one.starts)[:8]} == {f"short_{number:02}_new" for number in range(8)}

    many = 12
    alerts = "".join(alert(f"short_{node}_{number}", "calc: $value", *LEVELS, f"host labels: role={node}") for node in ("parent", "child") for number in range(many))
    timed(Case([chart(), {"do": "node", "node": "child", "labels": {"role": "child"}}, chart(node="child"), run(10, a=100, child__a=100)], alerts=alerts,
               rules=[rule(f"short_{number:02}_new") for number in range(20)], script=TIMED), then)


def test_reminders_go_with_others(timed):
    """No message of a pass waits for another alert's."""
    def then(root):
        s = sorted(map(Script, texts(root)), key=lambda one: one.starts)
        first, last = s[:2], s[2:]
        assert {one.name for one in first} == {"short_reminded_1", "short_reminded_2"} and together(first) == 2
        assert {one.name for one in last} == {"short_reminded_1", "short_reminded_2", "short_other_1", "short_other_2"}
        assert len(last) == together(last) == 4

    late = "".join(alert(name, "calc: $value", "every: 1s", "warn: $this > 1000") for name in ("short_other_1", "short_other_2"))
    repeat = "".join(alert(name, "calc: $value", "every: 1s", "warn: $this > 5", "repeat: warning 3s") for name in ("short_reminded_1", "short_reminded_2"))
    timed(Case([chart(), run(10, a=100), run(2, a=100), run(2, a=100000)], alerts=late + repeat, script=TIMED), then, is_new=True)


def test_one_after_the_other(timed):
    """The messages of one alert do not overtake each other. The alert of the same number on another node does not wait for them."""
    def then(root):
        s = sorted(map(Script, texts(root)), key=lambda one: one.starts)
        assert sorted((one.node, one.status) for one in s) == [(node, status) for node in ("child", "parent") for status in ("CRITICAL", "WARNING")]
        for node in ("child", "parent"):
            first, second = [one for one in s if one.node == node]  # in the order of their starts
            assert (first.status, second.status) == ("WARNING", "CRITICAL") and first.ends <= second.starts
        assert together(s[:2]) == 2 and len({call["alert"] for call in calls(root)}) == 1

    values = [{"a": value, "child__a": value} for value in (1, 100, 1000)]
    timed(Case([chart(), {"do": "node", "node": "child", "labels": {}}, chart(node="child"), run(9, **values[0]), run(1, real=True, **values[1]), run(8, real=True, **values[2])],
               alerts=olds("slow"), script=TIMED, start={"same_numbers": True}), then, is_new=True)


def test_most_at_once(timed):
    """64 scripts of health.d run at once. The others wait, the first one first."""
    def then(root):
        s = sorted(map(Script, texts(root)), key=lambda one: one.starts)
        order = [one.name for one in s]
        assert len(s) == 132 and together(s) == 64
        assert set(order[:64]) == set(names[68:]) and min(map(order.index, names[:4])) > 100
        assert killed(root) == []

    names = [f"slow_{number}" for number in range(132)]
    timed(Case([chart(), run(9, a=1), run(20, real=True, a=100)], alerts=olds(*names), script=TIMED), then, is_new=True)


def test_reminders_do_not_pile_up(timed):
    """No reminder goes while the message before is on its way, so the end of the alert does not wait for old reminders."""
    def then(root):
        told = [status for _, _, status in started(root)]
        assert told in (["WARNING"] * number + ["CLEAR"] for number in (2, 3))

    slow = alert("slow", "calc: $value", "every: 1s", "warn: $this > 5", "repeat: warning 1s")
    timed(Case([chart(), run(9, a=1), run(6, real=True, a=100), run(5, real=True, a=1)], alerts=slow, script=TIMED), then, is_new=True)


@pytest.mark.rules
def test_stop(timed):
    """The Agent ends while scripts run. It gives them a second more, and then ends those of each kind together."""
    def then(root):
        s = scripts(root)
        assert sorted(killed(root)) == [*(("error", f"ALERT RULES: the notification script of the alert '{name}' is stopped, because the Agent ends") for name in ("deaf_new", "tidy_new")),
                                        *(("error", f"HEALTH: alert notification '{name}' (pid N) is still running while the Agent ends - killing it") for name in sorted(names))]
        first = min(one.starts for one in s.values())
        for name, one in s.items():
            assert one.ends is None
            if name.startswith("tidy"):
                assert 3 < one.told - first < 8
            else:
                assert 4 < one.runs - first < 10
        with sqlite3.connect(root / "state.db") as db:
            assert db.execute("SELECT DISTINCT exec_code, flags & 12 FROM health_log_detail WHERE new_status = 3 AND exec_code <> 0").fetchall() == [(128, 12)]

    names = ["tidy_first", *(f"deaf_{number}" for number in range(6))]
    timed(Case([chart(), run(9, a=1), {"do": "stop", "after_ms": 3000}, run(20, real=True, a=100)], alerts=olds(*names), rules=[rule("deaf_new"), rule("tidy_new")], script=TIMED), then, is_new=True)


def test_node_goes(timed):
    """A node goes while the script of its alert runs. The script ends as it would, and what is left of the node is not touched."""
    def then(root):
        assert scripts(root)["slow"].ends and killed(root) == []

    timed(Case([chart(), {"do": "node", "node": "child", "labels": {}}, chart(node="child"), run(9, child__a=1), run(1, real=True, child__a=100), {"do": "remove_node", "node": "child"},
                run(4, real=True, a=1)], alerts=olds("slow"), script=TIMED), then, is_new=True)


@pytest.mark.rules
def test_restart(timed):
    """The end of the Agent stopped two messages. That of alerts.d is sent again after the start. That of health.d counts as failed, and the alert is raised anew."""
    def then(root):
        assert started(root) == [("once_new", "parent", "WARNING"), ("once", "parent", "WARNING")]
        history = {(one["alert"], one["when"], one["new"]["status"]): (one["notification"]["when"], one["notification"]["exec_code"], "EXEC_IN_PROGRESS" in one["notification"]["flags"]) for one in transitions(root)}
        assert history == {("once_new", START + 10, "WARNING"): (START + 100_002, 0, False), ("once", START + 10, "WARNING"): (START + 10, 128, False),
                           ("once", START + 100_010, "REMOVED"): (START + 10, 128, False), ("once", START + 100_010, "WARNING"): (START + 100_010, 0, False)}

    timed(Case([chart(), run(9, a=1), {"do": "stop", "after_ms": 3000}, run(20, real=True, a=100)], [chart(), run(12, a=100), HISTORY], alerts=olds("once"), rules=[rule("once_new")], script=TIMED), then, is_new=True)


@pytest.mark.rules
def test_sign_in_text(timed):
    def then(root):
        assert {call["name"]: call["value_text"] for call in calls(root)} == {"old": "-10 units", "new": "-10"}

    timed(Case([chart(), run(10, a=-100)], alerts=alert("old", "calc: $value", "every: 1s", "warn: $this < 0"), rules=[rule("new", warning={"below": 0}, critical={"below": -100})]), then)


def test_command_that_edits(timed):
    def then(root):
        edits = {call["name"]: call["edit"].split("edit-config ")[1] for call in calls(root)}
        assert edits == {"below": "health.d/below/b.conf=1=parent", "at": "health.d/a@b.conf=1=parent"}

    timed(Case([chart(), run(10, a=100)], files={f"health.d/{file}": alert(name, "calc: $value", *LEVELS) for name, file in (("below", "below/b.conf"), ("at", "a@b.conf"))}), then)


@pytest.mark.rules
def test_stop_does_not_add_up(timed):
    def then(root):
        last = [one.runs for one in scripts(root).values()]
        if len(last) != 4:
            pytest.fail("not all scripts ran")
        assert max(last) - min(last) < 3

    timed(Case([chart(), {"do": "stop", "after_ms": 3500}, run(20, real=True, a=100)], rules=[rule(f"deaf_{number}") for number in range(4)], script=TIMED), then, is_new=True)
