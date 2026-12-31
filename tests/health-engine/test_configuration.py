# SPDX-License-Identifier: GPL-3.0-or-later
"""Where the alerts of health.d come from: the files of the user and of the stock, requests of the configuration page, and what that page saved.

Small fixed cases are compared with outside/{layouts,durations,damaged,numbers,left_by_older}.txt, random ones with a --reference. In a fixed case no directory has two
alert files: the Agent reads them in the order of the file system. A run lasts 11 seconds, since health may sleep for 10: a shorter one
sees no alert.
"""

import copy
import hashlib
import itertools
import json
import os
import random
import re
from pathlib import Path

import pytest

import outside
import random_engine
import scenario
from test_behaviors import alert
from test_outside import DEFINITIONS, KNOWN, OUTSIDE, TREE, chart, check_all, config, form, left, values
from test_reference_readers import PROTOTYPE, agents, get  # noqa: F401 (agents is a fixture)

ALARMS = get("/api/v1/alarms", "all")
RELOAD = {"do": "reload"}
NODE = "00000000-0000-4000-8000-0000000000ff"


def put(root, files):
    """files: path -> the text or the bytes of a file, None for a directory, ("link", where) or ("locked", text) for a file that nobody may read."""
    for name, what in files.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        if what is None:
            path.mkdir(exist_ok=True)
        elif isinstance(what, tuple) and what[0] == "link":
            path.symlink_to(what[1])
        else:
            text = what[1] if isinstance(what, tuple) else what
            path.write_bytes(text if isinstance(text, bytes) else text.encode("utf-8", "surrogateescape"))
            if isinstance(what, tuple):
                path.chmod(0)


# ----------------------------------------------------------------------------------------------------------------------
# files of the user and of the stock

def rules(who, *names):
    return "".join(alert(name, "calc: $value", "every: 1s", "warn: $this > 5", f"info: {who}") for name in names)


def delete(name, where="health.d"):
    return {"do": "file", "in": where, "name": name}


def write(name, text, where="health.d"):
    return {"do": "file", "in": where, "name": name, "text": text}


USER, STOCK = rules("user", "one"), rules("stock", "one", "two")

# name -> files, and what changes before they are read again
LAYOUTS = {
    "same file": ({"health.d/a.conf": USER, "stock.d/a.conf": STOCK}, [delete("a.conf")]),
    "same alert": ({"health.d/a.conf": USER, "stock.d/b.conf": STOCK}, [delete("b.conf", "stock.d")]),
    "same alert in one file": ({"health.d/a.conf": USER + rules("again", "one"), "stock.d/b.conf": STOCK + rules("again", "two", "one")}, [delete("a.conf")]),
    "only stock": ({"stock.d/a.conf": STOCK}, [write("a.conf", USER)]),
    "no stock file": ({"health.d/a.conf": USER, "stock.d": None}, [write("b.conf", STOCK, "stock.d")]),
    "same file below": ({"health.d/d/a.conf": USER, "stock.d/d/a.conf": STOCK}, [delete("d/a.conf")]),
    "same directory": ({"health.d/d/a.conf": USER, "stock.d/d/b.conf": STOCK}, [write("d/b.conf", rules("later", "two"))]),
    "directory of the stock": ({"stock.d/d/a.conf": STOCK}, []),
    "deep": ({"health.d/1/2/3/4/a.conf": rules("user", "three"), "health.d/1/2/3/b.conf": USER}, [delete("1/2/3/b.conf")]),
    "deep in the stock": ({"stock.d/1/2/3/4/a.conf": rules("stock", "three"), "stock.d/1/2/3/b.conf": STOCK}, []),
    "names": ({"health.d/.conf": STOCK, "health.d/a.conf.bak": STOCK, "health.d/a.CONF": STOCK, "health.d/aconf": STOCK, "health.d/x.conf": USER,
               "health.d/README": STOCK,
               "stock.d/.conf": STOCK, "stock.d/y.con": STOCK}, [delete("x.conf")]),
    "shortest name": ({"health.d/a.conf": USER, "stock.d/.b.conf": STOCK}, []),
    "empty": ({"health.d/a.conf": "", "stock.d/a.conf": STOCK}, [write("a.conf", "# nothing\n")]),
    "link to a file": ({"elsewhere/x": USER, "health.d/a.conf": ("link", "../elsewhere/x"), "stock.d/a.conf": STOCK}, [delete("a.conf")]),
    "link to nothing": ({"health.d/a.conf": ("link", "absent"), "stock.d/a.conf": STOCK}, []),
    "link to a device": ({"health.d/a.conf": ("link", "/dev/null"), "stock.d/a.conf": STOCK}, []),
    "link to a directory": ({"elsewhere/a.conf": USER, "health.d/d": ("link", "../elsewhere"), "stock.d/d/a.conf": STOCK}, []),
    "link in the stock": ({"elsewhere/a.conf": STOCK, "stock.d/d": ("link", "../elsewhere"), "health.d/d/b.conf": USER}, []),
    "directory with the name of a file": ({"health.d/a.conf/b.conf": USER, "stock.d/a.conf": STOCK}, []),
    "file with the name of a directory": ({"health.d/d": USER, "stock.d/d/a.conf": STOCK}, []),
    "wrong lines": ({"health.d/a.conf": USER + "delay: up x\nfoo: 1\nwarn: ((\n\nalarm: no name\n\nalarm: two\non: test.a\n",
                     "stock.d/b.conf": "every: 1s\n" + STOCK}, []),
}


def look(names):
    return [TREE, *(config("get", name) for name in names), ALARMS]


def layout_steps(changes, names=("one", "two", "three")):
    return [chart(), chart("test.b", "test.other"), values(11, a=100), *look(names), *changes, RELOAD, values(11, a=100), *look(names)]


def layouts(program, root, engine):
    for name, (files, changes) in LAYOUTS.items():
        run = root / name.replace(" ", "-")
        put(run, files)
        yield f"# {name}\n"
        found = left(program, run, engine, [layout_steps(changes)], [], ("get", "file", "problem", "rejected", "rule"))
        yield from (line for line in found if not line.startswith("health_log_detail"))


UNITS = ["ns", "nanosecond", "nanoseconds", "us", "microsecond", "microseconds", "ms", "millisecond", "milliseconds", "s", "sec", "secs", "second", "seconds",
         "m", "min", "minute", "minutes", "h", "hr", "hrs", "hour", "hours", "d", "day", "days", "w", "wk", "week", "weeks", "mo", "M", "month", "months",
         "q", "quarter", "quarters", "y", "Y", "a", "year", "years",
         "S", "Sec", "SECONDS", "MIN", "Mo", "MS", "H", "Hours", "D", "DAYS", "W", "Q", "A", "YEARS", "x", "fortnights", "minuteminuteminute"]
DURATIONS = [*(f"7{unit}" for unit in UNITS), "7", "7 s", "7 HOURS", " 7  m ", "\t7m", "1h 30m", "1h30m", "1.5h", "0.4s", "0.5s", "-0.5s", "2500ms", "1500000000ns",
             "1e2s",
             "-7", "-7m", "- 7m", "-7 M", "7m ago", "7m AGO", "-7m ago", "7mago", "7 ago", "ago", "1h -30m", "--7m", "+7m", "never", "off", "OFF", "0", "-0", "0s",
             "x", "s", "7 x", "7m x", "7m,", "1,5h", "90y", "300y", "2147483647", "2147483648", "-2147483648", "-2147483649", "68y", "1e30", "inf", "nan"]


def durations(program, root, engine):
    """Every unit in each place of an alert file that has a duration. A wrong `every` refuses the alert, so it is in an alert for itself."""
    root.mkdir()
    written = "".join(alert(f"every_{number}", "calc: 1", f"every: {value}", on="test.none")
                      + alert(f"others_{number}", f"lookup: average {value.strip()} at {value.strip()} of value", "calc: $value", "every: 1s",
                              f"delay: up {value.strip()} down {value.strip()} max {value.strip()} multiplier 1.5",
                              f"repeat: warning {value.strip()} critical {value.strip()}", on="test.none") for number, value in enumerate(DURATIONS))
    for line in left(program, root, engine, [[]], [written], ("problem", "rejected")):
        if line.startswith("alert_hash "):
            row = json.loads(line.split(" ", 1)[1])
            line = f"alert_hash {json.dumps({key: value for key, value in row.items() if value is not None and key != 'hash_id'})}\n"
        yield line


def random_layout(draw):
    """Files and directories whose names meet, in both places."""
    files = {}

    def fill(directory, depth):
        for name in draw.sample(["a.conf", "b.conf", "c.conf", "z.conf", ".conf", "x.txt", "d", "e.conf", "f"], draw.randint(0, 5)):
            kind = draw.random()
            path = f"{directory}/{name}"
            if name in ("d", "f") or kind < 0.06:
                if kind < 0.15:
                    files[path] = ("link", draw.choice(["../elsewhere", "../health.d/d", "../stock.d", ".", "absent"]))
                elif depth < 5:
                    files[path] = None
                    fill(path, depth + 1)
            elif kind < 0.16:
                target = draw.choice(["../elsewhere/x", "/dev/null", "absent", "a.conf"])
                files[path] = draw.choice(["", ("locked", random_engine.alert_file(draw)), ("link", target)])
            else:
                files[path] = random_engine.alert_file(draw)

    fill("health.d", 0)
    fill("stock.d", 0)
    return {"elsewhere/x": random_engine.alert_file(draw), "elsewhere/l.conf": random_engine.alert_file(draw), **files, "stock.d": None}


def random_changes(draw, files):
    changes, names = [], [name for name, what in files.items() if isinstance(what, str) and "elsewhere" not in name]
    for name in draw.sample(names, min(3, len(names))):
        where, name = name.split("/", 1)
        changes.append(delete(name, where) if draw.random() < 0.6 else write(name, random_engine.alert_file(draw), where))
    return changes


# ----------------------------------------------------------------------------------------------------------------------
# payloads that are not as the page makes them

GONE = object()


class Raw(str):
    """Text for a place where JSON has a value, as it is."""


def text_of(value):
    """JSON, with each Raw as it is."""
    if isinstance(value, Raw):
        return str(value)
    if isinstance(value, dict):
        return "{" + ",".join(f"{json.dumps(key)}:{text_of(one)}" for key, one in value.items()) + "}"
    if isinstance(value, list):
        return "[" + ",".join(map(text_of, value)) + "]"
    return json.dumps(value)


def at(value, path):
    for key in path[:-1]:
        value = value[key]
    return value


def changed(path, value, name="one"):
    """A good payload in which the member of this path is another, with a name for it. A path begins at the alert with a dot, else at the definition of its rule."""
    payload, said = form(name), f"{path} {'gone' if value is GONE else text_of(value)[:200]}"
    path = path[1:].split(".") if path.startswith(".") else ["rules", 0, "config", *path.split(".")]
    if path[:2] == ["rules", "0"]:
        path[1] = 0
    where = at(payload, path)
    if value is GONE:
        del where[path[-1]]
    else:
        where[path[-1]] = value
    return said, text_of(payload)


def lookup(**members):
    """The lookup of a payload."""
    return {**form("one")["rules"][0]["config"]["value"]["database_lookup"], "after": -10, "dimensions": "value", **members}


GROUPS = ["average", "avg", "mean", "trimmed-mean", "trimmed-mean1", "trimmed-mean5", "trimmed-mean25", "incremental_sum", "incremental-sum", "median",
          "trimmed-median", "trimmed-median10",
          "percentile", "percentile25", "percentile95", "percentile99", "min", "max", "sum", "stddev", "cv", "rsd", "coefficient-of-variation", "ses", "ema", "ewma",
          "des", "percentage-of-samples",
          "countif", "percentage-of-time", "number-of-flaps", "number-of-times", "extremes", "latest", "none", ""]
WITH_CONDITION = ["countif", "percentage-of-samples", "percentage-of-time", "number-of-flaps", "number-of-times"]
CONDITIONS = ["=", "!=", ">", ">=", "<", "<=", "<>", "==", "x", ""]
WRITTEN = ["", ">5", " > 5 ", "!= gap", "<= -0.125", "=null", "previous", "5", "5 6", "!", "<>3", "  ", ">  \t 7", ">5\n", "nan", "x>5", "=1.005", ">1e400", ">0x10",
           "\u0000", ">\u00005"]
OPTIONS = ["nonzero", "flip", "reversed", "jsonwrap", "min2max", "average", "min", "max", "ms", "absolute", "abs", "absolute-sum", "display-absolute", "seconds",
           "null2zero", "objectrows", "google_json",
           "percentage", "unaligned", "match_ids", "match-ids", "match_names", "match-names", "anomaly-bit", "selected-tier", "raw", "jw-anomaly-rates",
           "natural-points", "virtual-points",
           "all-dimensions", "details", "debug", "plan", "minify", "group-by-labels", "label-quotes", "minimal", "long-keys", "mcp-info", "rfc3339",
           "cardinality-limit-all",
           "aligned", "Unaligned", "", "no-clear-notification"]
BORDERS = [2 ** 31 - 1, 2 ** 31, -2 ** 31, -2 ** 31 - 1, 2 ** 32, 2 ** 63 - 1, 2 ** 63, -2 ** 63, -2 ** 63 - 1, 2 ** 64 - 1, 2 ** 64, 10 ** 30]
NUMBERS = [0, 1, -1, 1.5, 0.125, -0.0, 1e300, Raw("1e400"), Raw("-1e400"), Raw("1e-400"), Raw("1E2"), "10", " 10", "10 ", "1.5", "1e3", "1e400", "nan",
           "inf", "ten", "", None, True, False, [], {}, [1]]
TEXTS = ["", "*", " ", "a b", "text\nwith lines", 'a "b" \'c\'', "\u00e9 \U0001f600", Raw('"\\ud800"'), "a\u0000b", "$this", "x" * 5000, None, True, 0, 5, 2.5, 1e30,
         Raw("1e400"), [], ["a"], {"a": 1}]
EXPRESSIONS = ["", "*", " ", "$this > 5", "$a +", "(1", "1 / 0", "nan", "$this > $green", "${a b} > 1", "1 2", "AND", "($this > 5) ? (1) : (0)", "$value*2.50", None,
               5, True, []]
FLAGS = [True, False, "yes", "No", "on", "OFF", "true", "maybe", "", 0, 1, 2.5, 0.0, Raw("-0"), None, [], {}]
PATTERNS = ["", "*", "!*", "a=b", "_os=linux", "role=parent *", "a = b  c=d", None, 5, True, []]
# what is no JSON for RFC 8259
STRICT = ["", " ", "null", "true", "5", '"text"', "[]", "{}", "{", "}", "[{}]", '{"a":1}', "not json", "\ufeff{}", "{}\n\n", "{} x", "{}{}", "{'a':1}", '{"a":1,}',
          "{a:1}", '{"a" 1}', '{"a":}', '{"a":01}', '{"a":+1}',
          '{"a":.5}', '{"a":1.}', '{"a":NaN}', '{"a":Infinity}', '{"a":True}', '{"a":nul}', '{"a":"\t"}', '{"a":"\\x"}', '{"a":"\\u12"}', '{"a":"b', '/* x */{}',
          "{}// x", '{"a":"\udcff"}', '{"\udcc3":1}',
          "[" * 40 + "]" * 40, '{"a":' * 31 + "1" + "}" * 31, '{"a":' * 32 + "1" + "}" * 32, '{"a":' * 33 + "1" + "}" * 33, "{\u0000}", "{}\u0000", "{}\u0000x"]


def wrong_rules():
    """Rules that no alert may have, after a good one: then all of the alert is refused."""
    delay = {"up": 0, "down": 0, "max": 0}
    changes = {"no on": ("match", {"host_labels": "*"}), "empty on": ("match", {"on": ""}),
               "never evaluated": ("value", {**form("one")["rules"][0]["config"]["value"], "update_every": 0}),
               **{f"multiplier {value}": ("action", {**form("one")["rules"][0]["config"]["action"], "delay": {**delay, "multiplier": value}})
                  for value in (Raw("1e400"), Raw("-1e400"), "nan", "inf", 1e39)}}
    return {name: form("one", **{member: value})["rules"][0] for name, (member, value) in changes.items()}


WRONG_RULES = wrong_rules()


def payloads():
    """Each kind of damage once: (name, payload)."""
    every = "value.update_every"
    found = [changed(every, value) for value in [*NUMBERS, *BORDERS, GONE]]
    found += [changed("value.database_lookup", lookup(after=value)) for value in [*BORDERS[:6], "-60", None, 1.9, -1.9, 60, -90, -3600]]
    found += [changed("value.database_lookup", lookup(before=value)) for value in [*BORDERS[:4], -60, 5]]
    found += [changed("value.database_lookup", lookup(time_group=group, time_group_condition=">", time_group_value=5)) for group in GROUPS]
    found += [changed("value.database_lookup", lookup(time_group=group, time_group_condition=condition, time_group_value=2.675)) for group in WITH_CONDITION
              for condition in CONDITIONS]
    found += [changed("value.database_lookup", lookup(time_group="countif", time_group_options=text, time_group_condition="<", time_group_value=1))
              for text in [*WRITTEN, None, 5]]
    found += [changed("value.database_lookup", lookup(time_group=group, time_group_value=value)) for group in ("percentile", "countif", "average")
              for value in [*NUMBERS, 99.999, -0.001]]
    found += [changed("value.database_lookup", {key: value for key, value in lookup(time_group=group).items() if key != gone})
              for group in ("average", "countif", "percentile") for gone in ("time_group", "time_group_condition", "time_group_value", "dims_group", "data_source",
                                                                             "options", "dimensions", "after")]
    found += [changed("value.database_lookup", lookup(dims_group=name)) for name in ("sum", "min", "max", "average", "min2max", "x", "", None)]
    found += [changed("value.database_lookup", lookup(data_source=name)) for name in ("samples", "percentages", "anomalies", "x", "", None)]
    found += [changed("value.database_lookup", lookup(options=options)) for options in [*([one] for one in OPTIONS), OPTIONS, ["unaligned", "none"],
                                                                                        ["unaligned", 5], [None], None, "unaligned", {}, ["min", "max"]]]
    found += [changed("value.database_lookup", lookup(dimensions=text)) for text in TEXTS]
    found += [changed("value.database_lookup", value) for value in (None, [], {}, "x", GONE)]
    found += [changed(path, text) for path in ("value.calculation", "conditions.warning_condition", "conditions.critical_condition")
              for text in [*EXPRESSIONS, GONE]]
    found += [changed(path, text) for path in ("summary", "info", "value.units", "action.recipient") for text in [*TEXTS, GONE]]
    found += [changed(path, text) for path in ("type", "component", "classification") for text in ("", None, 5, GONE)]
    found += [changed("action.execute", text) for text in ("", None, "/bin/true", "x", 5, GONE)]
    found += [changed(f"action.delay.{member}", value) for member in ("up", "max")
              for value in (60, 61, 3600, -5, "7", None, GONE, *BORDERS[:4])]
    found += [changed("action.delay.down", 60)]
    found += [changed("action.delay", {"up": 60, "down": 90, "max": 7200, "multiplier": value})
              for value in [*NUMBERS, 2.675, 16777217, 16777217.0, 18014399583223809, 3.4028235e38, 3.5e38, 1e39, 0.1]]
    found += [changed("action.repeat.enabled", value) for value in [*FLAGS, GONE]] + [changed(".rules.0.enabled", value) for value in [*FLAGS, GONE]]
    found += [changed("action.repeat", {"enabled": True, "warning": value, "critical": 120}) for value in (0, 1, -1, 3661, "60", None, *BORDERS)]
    found += [changed("action.options", value) for value in ([], ["no-clear-notification"], ["no-clear"], ["no-clear-notification", "x"], [1], None,
                                                             "no-clear-notification", GONE)]
    found += [changed("match.on", value) for value in ("", None, 5, True, "a b", "*", GONE)]
    found += [changed(f"match.{member}", value) for member in ("host_labels", "instance_labels") for value in [*PATTERNS, GONE]]
    found += [changed(path, value) for path in ("match", "value", "conditions", "action", "action.delay", "action.repeat") for value in (GONE, None, [], {}, 5)]
    found += [changed(".format_version", value) for value in (GONE, None, 0, 1.0, 1.9, "1", 2, -1, True, [])]
    found += [changed(".name", value) for value in (GONE, None, "", 5, "another", "a b", [])]
    found += [changed(".rules", value) for value in (GONE, None, {}, [], [None], ["x"], [{}])]
    found += [changed(".rules.0.type", value) for value in ("instance", "alarm", "", None, "t" * 40, GONE)]
    found += [changed(".rules.0.config", value) for value in (GONE, None, [])]
    found += [changed(".more", 1), changed("more", {"a": 1}), changed("hash", "x"), changed("source", 5)]
    good = form("one")
    other, off = form("one", "test.a")["rules"][0], {**good["rules"][0], "enabled": False}
    found += [("three rules, the last one wrong", text_of({**good, "rules": [other, *good["rules"], *form("one", value={"x": 1})["rules"]]})),
              *((f"two rules, {name}", text_of({**good, "rules": [*good["rules"], rule]})) for name, rule in WRONG_RULES.items()),
              ("two rules, one off", text_of({**good, "rules": [off, other]})),
              ("all rules off", text_of({**good, "rules": [off]})),
              ("members twice", text_of(good).replace('"update_every":1', '"update_every":1,"update_every":2').replace('"info":""', '"info":"a","info":"b"'))]
    return found + [(text_of(text)[:100], text) for text in STRICT]


def damaged_steps(draw, payloads, every=1, names=("one", "two")):
    """Each payload in all requests that have one, and what became of the alerts. every: how often to ask for the tree."""
    for number, text in enumerate(payloads):
        name = draw.choice(names) if draw else "one"
        yield from (config("userconfig", name, text), config("update", name, text), config("get", name), config("add", "new", text), config("test", name, text),
                    values(11, a=100, b=1000))
        if number % every == 0:
            yield from (TREE, ALARMS)
        yield from (config("get", "new"), config("remove", "new"))


def damaged(program, root, engine):
    root.mkdir()
    names, texts = zip(*payloads())
    steps = [chart(), chart("test.b", "test.other"), *KNOWN, values(11, a=100), *damaged_steps(None, texts, every=50)]
    names = iter(names)
    for kind, lines in itertools.groupby(left(program, root, engine, [steps], [alert("one", "calc: $value", "every: 1s", "warn: $this > 5")], ("get", "rejected")),
                                         key=lambda line: line.split(" ")[0]):
        if not kind.startswith("{"):
            yield f"# {kind}\n"
        for line in lines:
            if '"action=userconfig&' in line:
                yield f"# {next(names)}\n"
            yield line


def numbers(program, root, engine):
    """What the number or the condition of a lookup changes, over samples that differ, one of them missing: a percentile, what is cut off, what is counted."""
    root.mkdir()
    lookups = [(group, {"time_group_condition": "<", "time_group_value": value})
               for group in ("percentile", "percentile25", "trimmed-mean", "trimmed-median", *WITH_CONDITION) for value in (0, 20, 50.5, 80, 100)]
    lookups += [(group, {"time_group_options": text}) for group in WITH_CONDITION for text in (">= 20", "gap", "!= gap", "previous", "> previous")]
    steps = [step for group, members in lookups
             for step in (config("update", "one", text_of(form("one", value={"database_lookup": lookup(time_group=group, **members), "calculation": "", "units": "", "update_every": 1}))),
                          *(values(1, a=number and 10 * number * number) for number in (2, 9, 5, 1, 1, None, 3, 7, 4, 10, 6, 11)), ALARMS)]
    answers = left(program, root, engine, [[chart(), *steps]], [alert("one", "calc: $value", "every: 1s", "warn: $this > 5")], ("get",))
    found = [answer["alarms"]["test.a.one"]["value"] for answer in (json.loads(line)["answer"] for line in answers if ALARMS["path"] in line)]
    assert len(found) == len(lookups)
    yield from (f"{group} {json.dumps(list(members.values()))}: {number}\n" for (group, members), number in zip(lookups, found))


ODD = [*NUMBERS, *BORDERS, *TEXTS, *EXPRESSIONS, *PATTERNS]


def paths(value, path=()):
    """The place of each value in an object of JSON."""
    for key, one in value.items() if isinstance(value, dict) else enumerate(value) if isinstance(value, list) else ():
        yield (*path, key)
        yield from paths(one, (*path, key))


def damage(draw, payload, others):
    """Changes the payload at up to three places. Returns its text."""
    payload = copy.deepcopy(payload)
    twice = []
    for _ in range(draw.choice([0, 1, 1, 2, 3])):
        kind, places = draw.random(), list(paths(payload))
        lookups = [place for place in places if place[-1] == "database_lookup" and isinstance(at(payload, place)[place[-1]], dict)]
        if not places:
            break
        place = draw.choice(places)
        where, key = at(payload, place), place[-1]
        if kind < 0.2:
            del where[key]
        elif kind < 0.5:
            where[key] = copy.deepcopy(draw.choice(ODD))
        elif kind < 0.85 and lookups:
            found = at(payload, place := draw.choice(lookups))[place[-1]]
            found.update({"time_group": draw.choice(GROUPS), "after": draw.choice([0, -5, -60, -61, -90, -3600, 60]), "before": draw.choice([0, 0, -1, -60])})
            for member, probability, among in (("time_group_options", 0.4, WRITTEN), ("time_group_condition", 0.7, CONDITIONS),
                                               ("time_group_value", 0.7, [0, 5, 99.999, 0.125, 2.675, None, "7", -0.001, 1e18]),
                                               ("dims_group", 0.3, ["sum", "min", "max", "average", "min2max", "x", ""]),
                                               ("data_source", 0.3, ["samples", "percentages", "anomalies", "x"])):
                if draw.random() < probability:
                    found[member] = draw.choice(among)
            if draw.random() < 0.5:
                found["options"] = draw.sample([*OPTIONS, 5, None], draw.randint(0, 4))
        elif kind < 0.9 and isinstance(payload.get("rules"), list):
            payload["rules"].append(copy.deepcopy(draw.choice(draw.choice(others)["rules"])))
        elif kind < 0.95 and isinstance(where, dict):
            twice.append((key, draw.choice(ODD)))
        elif isinstance(where, dict):
            where[draw.choice(["more", "Name", "enabled ", "hash", "source_type"])] = draw.choice(ODD)
    text = text_of(payload)
    for key, value in twice:
        text = text.replace(f"{json.dumps(key)}:", f"{json.dumps(key)}:{text_of(value)},{json.dumps(key)}:", 1)
    if draw.random() < 0.05:
        place = draw.randrange(len(text))
        text = text[:place] + draw.choice(list('{}[]",:\\x1-+.e\' /\n\0')) + text[place + draw.randint(0, 1):]
    return text


# ----------------------------------------------------------------------------------------------------------------------
# what an older Agent saved

def saved_file(name, payload, **header):
    """A file of the configuration page. header: other members, None for one that is not there."""
    payload = payload if isinstance(payload, bytes) else payload.encode("utf-8", "surrogateescape")
    members = {"version": 1, "id": f"{PROTOTYPE}:{name}", "template": PROTOTYPE, "host": NODE.replace("-", ""), "path": "/health/alerts/prototypes", "type": "job",
               "source_type": "dyncfg", "source": "user=x",
               "created": 1600000000000000, "modified": 1600000001000000, "sync": "true", "user_disabled": "false", "saves": 3,
               "cmds": "get schema update remove enable disable userconfig ",
               "content_type": "application/json", "content_length": len(payload), **header}
    return "".join(f"{key}={value}\n" for key, value in members.items() if value is not None).encode() + b"---\n" + payload


def file_of(name):
    return "lib/config/" + f"{PROTOTYPE}:{name}".replace(":", "%3A") + ".dyncfg"


GOOD = json.dumps(form("one"))
NEW = json.dumps(form("new"))

# what json-c reads and RFC 8259 does not allow: how to make such a text out of a good one
LENIENT = {
    "comment": lambda text: "/* x */ " + text.replace('"rules"', '/* y */ "rules"') + " // z",
    "single quotes": lambda text: text.replace('"', "'"),
    "trailing commas": lambda text: text.replace("}", ",}").replace("]", ",]"),
    "a word after it": lambda text: text + " xyz",
    "another after it": lambda text: text + text.replace("$value * 2", "5"),
    "NaN": lambda text: text.replace('"time_group_value": 0', '"time_group_value": NaN'),
    "Infinity": lambda text: text.replace('"time_group_value": 0', '"time_group_value": -Infinity'),
    "no finite multiplier": lambda text: text.replace('"multiplier": 1', '"multiplier": NaN'),
    "True": lambda text: text.replace("true", "True").replace("false", "FALSE"),
    "zero before a number": lambda text: text.replace('"update_every": 1', '"update_every": 01'),
    "too large a number": lambda text: text.replace('"time_group_value": 0', '"time_group_value": 1e400'),
    "too large an integer": lambda text: text.replace('"update_every": 1', '"update_every": 99999999999999999999999'),
    "a byte that is no UTF-8": lambda text: text.replace('"info": ""', '"info": "a\udcffb"').replace('"component": "Disk"', '"component": "\udcc3"'),
    "a line in a text": lambda text: text.replace('"info": ""', '"info": "a\nb\tc\x01"'),
    "half a surrogate": lambda text: text.replace('"info": ""', '"info": "a\\ud800b"'),
    "a zero in a text": lambda text: text.replace('"info": ""', '"info": "a\\u0000b"'),
    "a zero byte": lambda text: text.replace('"info": ""', '"info": "a\0b"'),
    "a mark before it": lambda text: "\ufeff" + text,
    "deep": lambda text: text.replace('"info": ""', '"more": ' + "[" * 40 + "]" * 40),
    "a member twice": lambda text: text.replace('"update_every": 1', '"update_every": 5, "update_every": 1, "units": "x"'),
    "cut": lambda text: text[:len(text) // 2],
    "a letter lost": lambda text: text.replace('"rules":', '"rules"'),
}


def old_files():
    """Name of the case -> the files that the start finds."""
    def one(text=GOOD, **header):
        return {file_of("one"): saved_file("one", text, **header)}

    changed_options = json.dumps(form("one", value={**form("one")["rules"][0]["config"]["value"],
                                                    "database_lookup": lookup(options=["old-option", "unaligned", "abs"], time_group="old", dims_group="old")}))
    own_script = GOOD.replace('"execute": ""', '"execute": "/usr/local/bin/tell"')
    found = {"good": one(), **{name: one(make(GOOD)) for name, make in LENIENT.items()}}
    for name in ("comment", "cut", "a byte that is no UTF-8", "a word after it"):
        found[f"new, {name}"] = {file_of("new"): saved_file("new", LENIENT[name](NEW))}
    return {
        **found,
        "new": {file_of("new"): saved_file("new", NEW)}, "own script": one(own_script),
        "new, own script": {file_of("new"): saved_file("new", own_script.replace('"one"', '"new"'))},
        "default script": one(GOOD.replace('"execute": ""', '"execute": "./tell"')), "old options": one(changed_options),
        "another name": one(GOOD.replace('"name": "one"', '"name": "two"')),
        "no version": one(GOOD.replace('"format_version": 1, ', "")), "a member that came later": one(GOOD.replace('"instance_labels": "*"', '"x": 1')),
        "no text at all": {file_of("one"): b""}, "no payload": one(""), "half a header": {file_of("one"): saved_file("one", GOOD)[:60]},
        "header without an end": {file_of("one"): saved_file("one", GOOD).split(b"---")[0]},
        "other length": one(content_length=5), "no length": one(content_length=None), "other type of content": one(content_type="text/plain"),
        "no type of content": one(content_type=None),
        "off": one(user_disabled="true"), "new, off": {file_of("new"): saved_file("new", NEW, user_disabled="true")},
        "off, without a change": one("", user_disabled="true", source_type="user"),
        "never off": one(user_disabled=None), "saved by a file": one(source_type="user"), "newer version": one(version=99),
        "other template": one(template="health:alert"), "no id": one(id=None),
        "id of another": one(id=f"{PROTOTYPE}:two"), "other path": one(path="/other"), "old commands": one(cmds="get schema"), "other node": one(host="0" * 32),
        "no node": one(host=None),
        **{f"two rules, {name}": one(text_of({**form("one"), "rules": [*form("one")["rules"], WRONG_RULES[name]]})) for name in ("no on", "multiplier 1e400")},
        "old name of the file": {f"lib/config/{PROTOTYPE}:one.dyncfg": saved_file("one", GOOD)},
        "all off": {"lib/config/health%3Aalert%3Aprototype.dyncfg": saved_file("", "", id=PROTOTYPE, template=None, type="template", source_type="internal",
                                                                               source=None, user_disabled="true",
                                                                               content_type=None, content_length=None).split(b"---")[0]},
        "a name with a space": {file_of("a b"): saved_file("a b", GOOD)}, "a name with a colon": {file_of("a:b"): saved_file("a:b", GOOD)},
    }


def start_with(root, files):
    """The files that were left, for a node whose id is known."""
    put(root, {"lib/registry/netdata.public.unique.id": NODE, **files})


FILE = [alert("one", "calc: $value", "every: 1s", "warn: $this > 5"), alert("two", "calc: $value", "every: 1s", "crit: $this > 5", "exec: /bin/false")]


def left_by_older(program, root, engine):
    """Two starts for each file: the first has to leave it as it was. Then the alert is removed, saved again and removed for good."""
    for name, files in old_files().items():
        run = root / name.replace(" ", "-").replace(",", "")
        start_with(run, files)
        alerts = ("new",) if name.startswith("new") else ("one", "two")
        steps = [chart(), *KNOWN, values(11, a=100), TREE, *(config("get", one) for one in alerts), ALARMS]
        edits = [step for one in alerts[:1] for step in (config("remove", one), values(11, a=100), TREE, config("add", one, json.dumps(form(one))), RELOAD,
                                                         values(11, a=100), config("remove", one), TREE)] + [DEFINITIONS]
        yield f"# {name}\n"
        yield from (line for line in left(program, run, engine, [steps, [*steps[:5], ALARMS, *edits]], FILE,
                                          ("get", "cloud")) if line.startswith(("{", "saved", "log", "alert_hash ")))


# ----------------------------------------------------------------------------------------------------------------------

def short(lines):
    """Of the lines after each `# name`: the messages of the page, the names of the files that it saved, and a digest of all."""
    groups = []
    for line in lines:
        if line.startswith("# "):
            groups.append([line])
        else:
            groups[-1].append(line)
    for name, *group in groups:
        said = [line[6:line.index(' "')] for line in group if line.startswith("saved ")]
        for r in (json.loads(line) for line in group if f'"path": "{outside.CONFIG}"' in line):
            message = re.search(r'^\{"status":\d+,"(?:message|errorMessage)":"(.*)"\}$', r["answer"], re.DOTALL)
            action = re.search("action=([a-z]*)", r.get("query", "action="))[1]
            if message and action != "test":  # always refused
                said.append(f"{action} {r['code']} {message[1]}")
        yield f"{hashlib.sha256(''.join(group).encode('utf-8', 'surrogateescape')).hexdigest()[:16]} {json.dumps([name[2:-1], *said])}\n"


@pytest.mark.parametrize("case", [layouts, durations, damaged, numbers, left_by_older], ids=lambda case: case.__name__)
def test_as_stored(pytestconfig, tmp_path, case):
    if not pytestconfig.getoption("--agent"):
        pytest.skip("no --agent given")
    check_all(pytestconfig, case.__name__, lambda program, name, engine: list(case(program, tmp_path / name, engine)),
              *([] if case in (layouts, durations, numbers) else [lambda lines: list(short(lines))]))


@pytest.fixture(scope="module")
def stock(pytestconfig, tmp_path_factory):
    """The definitions of the stock alerts as the page gets them."""
    if not pytestconfig.getoption("--reference"):
        pytest.skip("needs --reference")
    trace = scenario.play(Path(pytestconfig.getoption("--reference")).resolve(), tmp_path_factory.mktemp("stock"), [{"do": "start"}],
                          scenario.stock(*(path.name for path in scenario.STOCK_ALERTS.glob("*.conf"))), engine="c")
    return [json.loads(r["text"]) for r in scenario.records(trace, "config")]


def play_random(config, agents, tmp_path, name, part, count, make):
    """make(draw) gives the runs of a scenario, its alert files, its netdata.conf and the files that both Agents find."""
    failed = []
    for number in range(part, count, 8):
        draw = random.Random(f"{name} {config.getoption('--seed')} {number}")
        runs, alerts, conf, files = make(draw)
        root = tmp_path / str(number)
        for who in ("refc", "rust"):
            start_with(root / who, files) if name == "older" else put(root / who, files)
        off = [re.split("%3A|:", path)[-1].removesuffix(".dyncfg") for path, text in files.items() if isinstance(text, bytes) and b"user_disabled=true" in text]
        difference, _ = outside.play_on_both(*agents, root, runs, alerts, conf, off=off)
        if difference:
            failed.append(f"{number}, {difference}")
        for path in root.rglob("*.conf"):  # or nobody can delete the directory of the test
            if not path.is_symlink() and not os.access(path, os.R_OK):
                path.chmod(0o600)
    assert not failed, "\n".join(failed[:5])


@pytest.mark.reference
@pytest.mark.parametrize("part", range(8))
def test_random_layouts(pytestconfig, agents, tmp_path, part):
    def make(draw):
        files = random_layout(draw)
        steps = [{"do": "start"}, *layout_steps(random_changes(draw, files), random_engine.ALERTS)]
        return [steps, [{**steps[0], "at": 1_700_100_000, "restart": True}, *steps[1:4], *look(random_engine.ALERTS)]], {}, "", files

    play_random(pytestconfig, agents, tmp_path, "layouts", part, pytestconfig.getoption("--count") // 100, make)


@pytest.mark.reference
@pytest.mark.parametrize("part", range(8))
def test_random_payloads(pytestconfig, agents, stock, tmp_path, part):
    """40 payloads in a run."""
    def make(draw):
        payloads = [damage(draw, {**draw.choice(stock), "name": "one"} if draw.random() < 0.5 else form("one", draw.choice(["test.context", "test.a"])), stock)
                    for _ in range(40)]
        first = [{"do": "start"}, chart(), chart("test.b", "test.other"), *KNOWN, values(11, a=100, b=1000), *damaged_steps(draw, payloads)]
        return [first, [{**first[0], "at": 1_700_100_000, "restart": True}, *first[1:7], TREE, ALARMS, RELOAD, values(11, a=1), DEFINITIONS, TREE,
                        ALARMS]], {"a.conf": "".join(FILE)}, "", {}

    play_random(pytestconfig, agents, tmp_path, "payloads", part, pytestconfig.getoption("--count") // 200, make)


@pytest.mark.reference
@pytest.mark.parametrize("part", range(8))
def test_random_files_left(pytestconfig, agents, stock, tmp_path, part):
    """Up to four files that an older Agent left, two starts, and edits in the second one."""
    def make(draw):
        files, names = {}, draw.sample(["one", "two", "new", "newer"], draw.randint(1, 4))
        for name in names:
            text = damage(draw, {**draw.choice(stock), "name": name} if draw.random() < 0.3 else form(name),
                          stock) if draw.random() < 0.7 else json.dumps(form(name))
            if draw.random() < 0.3:
                text = text.replace('"execute": ""', f'"execute": "{draw.choice(["/bin/false", "./tell", "x y"])}"')
            if draw.random() < 0.5:
                text = draw.choice(list(LENIENT.values()))(text)
            header = {"user_disabled": draw.choice(["true", "false"]), "source_type": draw.choice(["user", "internal"]), "content_length": 7,
                      "content_type": "text/plain", "saves": 0, "cmds": "get"}
            files[file_of(name)] = saved_file(name, text, **{key: value for key, value in header.items() if draw.random() < 0.15})
            if draw.random() < 0.05:  # two files for one alert
                files[f"lib/config/{PROTOTYPE}:{name}.dyncfg"] = saved_file(name, json.dumps(form(name, summary="another")))
            if draw.random() < 0.05:
                files[file_of(name)] = files[file_of(name)][:draw.randrange(len(files[file_of(name)]))]
        first = [{"do": "start"}, chart(), chart("test.b", "test.other"), *KNOWN, values(11, a=100, b=1000), *look(["one", "two", "new", "newer"])]
        edits = [config(draw.choice(["remove", "disable", "enable", "get"]), draw.choice(names)) if draw.random() < 0.6 else
                 config("update", name := draw.choice(names), json.dumps(form(name))) for _ in range(6)]
        second = [{**first[0], "at": 1_700_100_000, "restart": True}, *first[1:], *(step for edit in edits for step in (edit, values(11, a=100, b=0), TREE)), RELOAD,
                  values(11, a=100), *first[-6:]]
        return [first, second], {"a.conf": "".join(FILE)}, "", files

    play_random(pytestconfig, agents, tmp_path, "older", part, pytestconfig.getoption("--count") // 100, make)


def test_a_name_that_is_too_long(pytestconfig, tmp_path):
    """A name that no file can have is refused, instead of being used until the next restart. An alert of a file with such a name works, but cannot be changed."""
    if not (agent := pytestconfig.getoption("--agent")):
        pytest.skip("needs --agent")
    fits, long = "x" * 200, "y" * 240
    steps = [chart(), config("add", fits, json.dumps(form(fits))), config("add", "z" * 240, json.dumps(form("z" * 240))), config("get", long), config("disable", long),
             config("update", long, json.dumps(form(long, on="test.none"))), config("get", "z" * 240), config("get", long), values(11, a=100), TREE, ALARMS]
    trace = outside.play(Path(agent).resolve(), tmp_path, [{"do": "start"}, *steps], {"a.conf": alert(long, "calc: $value", "every: 1s", "warn: $this > 5")})
    *answers, tree, alarms = scenario.records(trace, "get")
    assert [one["code"] for one in answers] == [202, 500, 200, 500, 500, 400, 200], answers
    assert all("nothing was changed" in answers[number]["answer"] for number in (1, 3, 4)) and answers[2]["answer"] == answers[6]["answer"]
    listed = json.loads(tree["answer"])["tree"]["/health/alerts/prototypes"]
    assert {id.split(":")[-1]: (one["status"], one["user_disabled"]) for id, one in listed.items()} == {
        "prototype": ("accepted", False), fits: ("accepted", False), long: ("running", False)}
    assert set(json.loads(alarms["answer"])["alarms"]) == {f"test.a.{fits}", f"test.a.{long}"}
    assert [path.name.count("x") for path in (tmp_path / "lib/config").iterdir()] == [200]


def off_steps():
    """What a person does -> the code, whether the alert is on, whether the page says that somebody has switched off this alert itself."""
    on, off = json.dumps(form("one")), json.dumps(form("one")).replace('"enabled": true, "type"', '"enabled": false, "type"')
    assert on != off
    return [
        ("a new alert", config("add", "one", on), 202, True, False),
        ("all rules off", config("update", "one", off), 298, False, False),
        ("a rule on again", config("update", "one", on), 202, True, False),
        ("switched off", config("disable", "one"), 200, False, True),
        ("new rules", config("update", "one", on), 298, False, True),
        ("new rules, all off", config("update", "one", off), 298, False, True),
        ("new rules, on again", config("update", "one", on), 298, False, True),
        ("after a reload", RELOAD, None, False, True),
        ("switched on", config("enable", "one"), 202, True, False),
        ("all alerts off", config("disable"), 200, False, False),
        ("new rules while all are off", config("update", "one", on), 298, False, False),
        ("a reload while all are off", RELOAD, None, False, False),
        ("all alerts on", config("enable"), 200, True, False),
        ("removed", config("remove", "one"), 200, None, None),
        ("all off, and no alert", config("disable"), 200, None, None),
        ("a new alert while all are off", config("add", "one", on), 298, False, False),
        ("all on again", config("enable"), 200, True, False),
    ]


def is_in_use(answers):
    """Of the answers to TREE and ALARMS: (whether the page shows the alert as on, whether somebody has switched it off, whether it is on a chart)."""
    listed = {id: one for paths in json.loads(answers[0]["answer"])["tree"].values() for id, one in paths.items()}.get(f"{PROTOTYPE}:one", {})
    # one of a file is "running" until it is changed
    return {"accepted": True, "running": True, "disabled": False}.get(listed.get("status")), listed.get("user_disabled"), "test.a.one" in json.loads(answers[1]["answer"])["alarms"]


@pytest.mark.parametrize("of_file", [False, True], ids=["of the page", "of a file"])
def test_new_rules_do_not_switch_an_alert_on(pytestconfig, tmp_path, of_file):
    """An alert that somebody has switched off, itself or with all others, stays off when it gets other rules, and never runs meanwhile. The C engine
    switched it on until the next start (netdata #25904), so there is no reference."""
    if not (agent := pytestconfig.getoption("--agent")):
        pytest.skip("needs --agent")
    steps = off_steps()
    files = {}
    if of_file:  # it cannot be removed for good, nor added
        files = {"a.conf": alert("one", "calc: $value", "every: 1s", "warn: $this > 5")}
        steps = steps[1:next(i for i, step in enumerate(steps) if step[0] == "removed")]
    played = [step for _, asked, *_ in steps for step in (asked, values(2, a=100), TREE, ALARMS)]
    trace = outside.play(Path(agent).resolve(), tmp_path, [{"do": "start"}, chart(), values(11, a=100), ALARMS, *played], files)

    records = iter(scenario.records(trace))
    next(record for record in records if record["r"] == "get")
    for what, asked, code, is_on, is_switched_off in steps:
        answers, others = [], []
        for record in records:
            (answers if record["r"] == "get" else others).append(record)
            if record["r"] == "get" and record["path"] == ALARMS["path"]:
                break
        if code:
            assert (answers[0]["code"], answers[0]["query"]) == (code, asked["query"]), (what, answers[0])
        assert is_in_use(answers[-2:]) == (is_on, is_switched_off, bool(is_on)), what
        if not is_on:
            assert not [one for one in others if one["r"] == "eval" or one.get("to", "REMOVED") != "REMOVED"], what

    # the next start
    first = [{"do": "start", "at": 1_700_100_000, "restart": True}, chart(), values(11, a=100), TREE, ALARMS]
    trace = outside.play(Path(agent).resolve(), tmp_path, [*first, config("disable", "one"), config("update", "one", json.dumps(form("one"))), TREE, ALARMS], files)
    assert is_in_use(list(scenario.records(trace, "get"))[:2]) == (True, False, True)
    trace = outside.play(Path(agent).resolve(), tmp_path, [{**first[0], "at": 1_700_200_000}, *first[1:]], files)
    assert is_in_use(list(scenario.records(trace, "get"))) == (False, True, False)
    assert not list(scenario.records(trace, "entry"))


@pytest.mark.parametrize("change", ["update", "add"])
@pytest.mark.parametrize("before, after", [("enable", "disable"), ("disable", "enable")])
def test_all_alerts_are_switched_while_one_gets_new_rules(pytestconfig, tmp_path, change, before, after):
    """What somebody wants of all alerts holds for this one too, although its rules were on or off by what the page said before."""
    if not (agent := pytestconfig.getoption("--agent")):
        pytest.skip("needs --agent")
    on = json.dumps(form("one"))
    steps = [*([config("add", "one", on)] if change == "update" else []), config(before), {"do": "when_changed", "alert": "one", "questions": [config(after)]}, config(change, "one", on),
             values(5, a=100), TREE, ALARMS, config("disable" if after == "enable" else "enable"), values(5, a=100), TREE, ALARMS]
    trace = outside.play(Path(agent).resolve(), tmp_path, [{"do": "start"}, chart(), values(11, a=100), *steps], {})
    *_, changed, tree, alarms, _, last_tree, last_alarms = scenario.records(trace, "get")
    is_on = after == "enable"
    assert changed["code"] == (202 if is_on else 298), changed
    assert is_in_use([tree, alarms]) == (is_on, False, is_on)
    assert is_in_use([last_tree, last_alarms]) == (not is_on, False, not is_on)
