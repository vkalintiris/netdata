# SPDX-License-Identifier: GPL-3.0-or-later
"""Random scenarios of the whole engine: few charts, few names and few values, so that rules meet often.

The rules use each other, all sources of values, delays, repeats, labels. In between, labels, names and variables change,
charts come and go, alerts are silenced or switched off, files are read again, the machine sleeps, nodes disconnect,
the Agent crashes or starts again, and the API is asked what names stand for. Some runs have more than one node.

random_engine.txt has the digests of the traces that the C engine gave in many such runs. To store them again, after a change of the
steps here, of the trace, or of what alerts shall do: python3 random_engine.py AGENT [ENGINE]
"""

import concurrent.futures
import hashlib
import random
import sys
import tempfile
from pathlib import Path

import scenario as player

DIGESTS = Path(__file__).with_name("random_engine.txt")

CONTEXTS = ["test.disk", "test.net", "test.dotted.name", "test.a"]
CHARTS = ["test.a", "test.b", "test.c", "test.d", "test.e", "test.dotted.name"]
DIMENSIONS = ["value", "used", "free", "two words", "dotted.name"]
ALERTS = ["one", "two", "three", "four", "five", "value", "limit", "value_raw", "dotted.name"]
VARIABLES = ["limit", "used", "size", "value", "value_raw", "dotted.name", "test.disk.value", "test.a.value",
             "test.disk.size", "test.net.limit", "test.a.size", "test.dotted.name.size", "test.b.limit"]
LABELS = {"kind": ["a", "ab", "b", "!x", "a b", "=x", "x=y", "größe"], "device": ["sda", "sdb", "", "/dev/x*y"], "role": ["db", "web", "web1", "*"], "ro": ["w"]}
NAMES = ["pretty", "nice", "a", "x y", "test.a"]
FAMILIES = ["disks", "", "other", "a/b"]
VALUES = [0, 0, 1, 2, 5, 10, 50, 90, 100, 100, 1000, -5, 10 ** 15, 2 ** 53 + 1]
THRESHOLDS = VALUES + ["12.345678901", "0.00000004", "-0.00000004", "-1e999", "1e999", "nan", "123456789012345678901", "1e-300"]
SPECIAL = ["$this", "$this", "$this", "$status", "$now", "$after", "$before", "$last_collected_t", "$update_every", "$WARNING", "$CLEAR", "$REMOVED", "$UNDEFINED", "$UNINITIALIZED", "$unknown"]
GROUPS = ["average", "average", "max", "min", "sum", "countif(>5)", "countif(!=0)", "latest", "median", "stddev", "cv", "ses", "des", "extremes", "incremental_sum",
          "trimmed-mean25", "percentile95", "percentage-of-time(>5)", "percentage-of-samples(<10)", "number-of-flaps(>5)", "number-of-times(>50)"]
OPTIONS = ["unaligned", "percentage", "absolute", "null2zero", "min2max", "anomaly-bit", "match-names", "match-ids"]
NODES = ["web", "db"]


def labels(draw, most=3):
    return {name: draw.choice(LABELS[name]) for name in draw.sample(list(LABELS), draw.randint(0, most))}


def pattern(draw, words):
    word = draw.choice([*words, "*", "a*", "*b", "*o*", "t*e*", "x"]).replace(" ", "\\ ")
    return draw.choice(["", "", "", "!"]) + word


def label_pattern(draw):
    parts = []
    for name in draw.sample(list(LABELS), draw.randint(1, 2)):
        parts.append(name + draw.choice(["=", "=", " = "]) + " ".join(pattern(draw, LABELS[name]) for _ in range(draw.randint(1, 3))))
    return " ".join(parts + draw.choice([[], [], ["*"], [draw.choice(list(LABELS))]]))


def variable(draw):
    if draw.random() < 0.1:
        return draw.choice(["$green", "$red", "${red}", "$greenish"])
    kind = draw.random()
    if kind < 0.5:
        return draw.choice(SPECIAL)
    name = draw.choice(DIMENSIONS + ALERTS + VARIABLES)
    if kind < 0.65:
        name = f"{draw.choice(CONTEXTS + CHARTS)}.{name}"
    if kind > 0.9:
        name += draw.choice(["_raw", "_last_collected_t"])
    return f"${{{name}}}"


def ask(draw, charts):
    """Asks the API what a name stands for."""
    name = variable(draw).strip("${}")
    return {"do": "get", "path": "/api/v1/variable", "query": f"chart={draw.choice(charts)}&variable={name}"}


def expression(draw):
    kind = draw.random()
    if kind < 0.5:
        return variable(draw)
    if kind < 0.9:
        operator = draw.choice(["+", "-", "*", "/", "%"])
        return f"{variable(draw)} {operator} {draw.choice([variable(draw), draw.choice(VALUES)])}"
    return draw.choice(["1 / 0", "nan", "0", "5"])


def condition(draw):
    limit = draw.choice(VALUES)
    kind = draw.random()
    if kind < 0.3:
        level = draw.choice(["WARNING", "CRITICAL"])
        return f"$this {draw.choice('<>')} (($status >= ${level}) ? ({limit}) : ({draw.choice(VALUES)}))"
    if kind < 0.8:
        return f"{expression(draw)} {draw.choice(['>', '<', '>=', '==', '!='])} {limit}"
    if kind < 0.9:
        return f"$this > {limit} {draw.choice(['AND', 'OR'])} {expression(draw)}"
    return expression(draw)


def duration(draw):
    if draw.random() < 0.1:
        return draw.choice(["-10s", "-1s", "7s", "1h", "2000000000s", "2147483647s", "-2147483648s"])
    return f"{draw.choice([0, 1, 3, 5, 10, 20, 45, 120])}s"


def rule(draw):
    template = draw.random() < 0.75
    lines = [f"{'template' if template else 'alarm'}: {draw.choice(ALERTS)}", f"on: {draw.choice(CONTEXTS if template else CHARTS + ['test.pretty'])}"]
    if draw.random() < 0.4:
        after = draw.choice([5, 10, 30, 60, 1, 300, 4000, 100_000])
        at = draw.choice(["", "", "", f" at -{draw.choice([5, 10, 30, 4000])}s", " at 5s"])
        options = "".join(f" {option}" for option in draw.sample(OPTIONS, draw.choice([0, 0, 1, 2])))
        of = draw.choice(["", f" of {draw.choice(DIMENSIONS[:3])}", " of used,free", " of nothing", " of *", " of !used *", " of two*", " of all"])
        lines.append(f"lookup: {draw.choice(GROUPS)} -{after}s{at}{options}{of}")
    if draw.random() < 0.6:
        lines.append(f"calc: {expression(draw)}")
    if len(lines) < 3 or draw.random() < 0.9:
        lines.append(f"every: {draw.choice([1, 1, 2, 3, 5, 5, 7, 10, 60])}s")
    if len(lines) == 3 and lines[2].startswith("every"):  # it needs one more
        lines.append(f"{draw.choice(['warn', 'crit'])}: {condition(draw)}")
    optional = {
        0.7: lambda: f"warn: {condition(draw)}",
        0.6: lambda: f"crit: {condition(draw)}",
        0.4: lambda: f"delay: up {duration(draw)} down {duration(draw)} multiplier {draw.choice([1, 1.5, 2, 0.5, 1e9, 1e30, 1.1, 0, -1, -2.5])} max {draw.choice(['', duration(draw)])}",
        0.3: lambda: f"repeat: {draw.choice(['off', f'warning {duration(draw)}', f'critical {duration(draw)}', f'warning {duration(draw)} critical {duration(draw)}'])}",
        0.25: lambda: f"chart labels: {label_pattern(draw)}",
        0.15: lambda: f"host labels: {label_pattern(draw)}",
        0.2: lambda: "options: no-clear-notification",
        0.31: lambda: f"info: {text(draw)}",
        0.32: lambda: f"summary: {text(draw)}",
        0.21: lambda: f"to: {draw.choice(['sysadmin', 'silent'])}",
        0.1: lambda: f"exec: {draw.choice(['/bin/true', '/bin/false', '/nonexistent'])}",
        0.11: lambda: f"hosts: {draw.choice(['unittest', '*b', '!web *', 'db'])}",
        0.08: lambda: f"plugin: {draw.choice(['health-trace', 'x', '!x *', 'h*'])}",
        0.09: lambda: f"module: {draw.choice(['*none*', 'x', '!x *'])}",
        0.12: lambda: f"units: {draw.choice(['%', 'x y'])}",
        0.13: lambda: "class: Errors",
        0.05: lambda: "os: !*",
        0.51: lambda: f"green: {draw.choice(THRESHOLDS)}",
        0.52: lambda: f"red: {draw.choice(THRESHOLDS)}",
    }
    lines += [line() for probability, line in optional.items() if draw.random() < probability]
    return "\n".join(lines) + "\n\n"


def text(draw):
    parts = ["on ", "${family}", "${label:kind}", "${label:device}", "${label:none}", "${label:", "$family", "$", "}", "${x}", "${label:" + "k" * 95 + "}", " %"]
    return "".join(draw.choice(parts) for _ in range(draw.randint(1, 5)))


def alert_file(draw):
    return "".join(rule(draw) for _ in range(draw.randint(1, 10)))


def silence(draw):
    parts = [f"cmd={draw.choice(['SILENCE', 'SILENCE', 'DISABLE', 'RESET', 'RESET', 'SILENCE ALL', 'DISABLE ALL', 'LIST'])}"]
    words = {"alarm": ALERTS, "template": ALERTS, "chart": CHARTS + ["test.pretty"], "context": CONTEXTS, "hosts": ["unittest", *NODES]}
    for key in draw.sample(list(words), draw.choice([0, 1, 1, 2])):
        patterns = [pattern(draw, words[key]) for _ in range(draw.randint(1, 2))]
        parts.append(f"{draw.choice([key, key.upper()])}={' '.join(patterns)}")
    draw.shuffle(parts)
    return {"do": "silence", "query": "&".join(parts)}


class Run:
    """The steps of one run of the Agent. Charts are the same after a restart."""

    def __init__(self, draw, charts, nodes):
        """nodes: beside the first one, each with the charts that it has all the time."""
        self.draw = draw
        self.charts = charts
        self.nodes = nodes
        self.present = []

    def chart(self):
        name = self.draw.choice(list(self.charts))
        chart = self.charts[name]
        if name in self.present:
            for member, probability, value in (("labels", 0.7, lambda: labels(self.draw)), ("name", 0.2, lambda: self.draw.choice(NAMES)),
                                               ("context", 0.2, lambda: self.draw.choice(CONTEXTS)), ("family", 0.2, lambda: self.draw.choice(FAMILIES)),
                                               ("every", 0.1, lambda: self.draw.choice([1, 2, 3, 5]))):
                if self.draw.random() < probability:
                    chart[member] = value()
        else:
            self.present.append(name)
        return {"do": "chart", "id": name, **chart}

    def run(self):
        draw = self.draw
        values = {}
        for name in self.present + [f"{node}:{name}" for node, names in self.nodes.items() for name in names]:
            if draw.random() < 0.85:
                dimensions = [dimension["id"] for dimension in self.charts[name.split(":")[-1]]["dims"] if draw.random() < 0.95]
                values[name] = {dimension: [draw.choice([*VALUES, None]) for _ in range(draw.randint(1, 4))] if draw.random() < 0.3
                                else draw.choice(VALUES) for dimension in dimensions}
        return {"do": "run", "n": draw.choice([1, 3, 10, 10, 20, 30, 70]), "set": values}

    def other(self):
        draw = self.draw
        if self.nodes and draw.random() < 0.25:
            node = {"node": draw.choice(list(self.nodes))}
            return [draw.choice([{"do": "labels", **node, "labels": labels(draw)}, {"do": "online", **node, "on": draw.choice([0, 1, 1])},
                                 {"do": "variable", **node, "name": draw.choice(VARIABLES), "value": draw.choice(VALUES)}])]
        kind = draw.random()
        if kind < 0.2 or not self.present:
            return [self.chart()]
        if kind < 0.35:
            where = {"chart": draw.choice(self.present)} if draw.random() < 0.5 else {}
            return [{"do": "variable", **where, "name": draw.choice(VARIABLES), "value": draw.choice(VALUES)}]
        if kind < 0.42:
            return [{"do": "labels", "labels": labels(draw)}]
        if kind < 0.47:
            name = draw.choice(list(LABELS))
            return [{"do": "label", "chart": draw.choice(self.present), "name": name, "value": draw.choice(LABELS[name])}]
        if kind < 0.54:
            name = draw.choice(self.present)
            back = [self.run(), {"do": "chart", "id": name, **self.charts[name]}] if draw.random() < 0.5 else []
            return [{"do": "obsolete", "chart": name}, *back]
        if kind < 0.59:
            told = {"do": "free_when_told", "alert": draw.choice(ALERTS)} if draw.random() < 0.4 else {"do": "free"}
            return [{**told, "chart": self.present.pop(draw.randrange(len(self.present)))}]
        if kind < 0.61:
            return [{"do": "disconnect"}]
        if kind < 0.68:
            return [{"do": "switch", "alert": draw.choice(ALERTS), "on": draw.random() < 0.5}]
        if kind < 0.8:
            return [silence(draw)]
        if kind < 0.87:
            return [{"do": "suspend", "seconds": draw.choice([1, 2, 30, 100, 1000, 100_000, 31_536_000, -1, -5, -100, -100_000])}]
        change = [{"do": "file", "name": draw.choice(["a.conf", "b.conf"]), "text": alert_file(draw)}] if draw.random() < 0.7 else []
        return [*change, {"do": "reload"}]

    def steps(self, start):
        nodes = [step for node, names in self.nodes.items() for step in
                 [{"do": "node", "node": node, "labels": labels(self.draw)}, *({"do": "chart", "node": node, "id": name, **self.charts[name]} for name in names)]]
        steps = [start, *nodes, *(self.chart() for _ in range(self.draw.randint(1, 5))), self.run()]
        for _ in range(self.draw.randint(5, 25)):
            steps += self.run(), *(self.other() if self.draw.random() < 0.5 else [])
            if self.present and self.draw.random() < 0.3:
                steps += (ask(self.draw, self.present) for _ in range(5))
        return list(staying(steps))


def staying(steps):
    """The steps, where a chart that is made again does not go later, in the middle of a run, because only then somebody is told."""
    leaving = None
    for step in steps:
        if step["do"] == "free_when_told":
            leaving = step["chart"]
        elif step["do"] == "chart" and "node" not in step and step["id"] == leaving:
            yield {"do": "free_when_told", "alert": "nobody", "chart": leaving}
            leaving = None
        yield step


def scenario(draw):
    """Returns the lists of steps of one or two runs, the alert files, and what is in netdata.conf."""
    charts = {}
    for name in CHARTS:
        dimensions = draw.sample(DIMENSIONS, draw.randint(1, 4))
        charts[name] = {
            "context": draw.choice(CONTEXTS), "family": draw.choice(FAMILIES), "labels": labels(draw), "every": draw.choice([1, 1, 1, 2, 5, 10]),
            "units": draw.choice(["units", "units", "%", "MiB/s"]),
            "dims": [{"id": name, "algo": draw.choice(["absolute", "absolute", "absolute", "incremental", "percentage-of-absolute-row"]), "mul": draw.choice([1, 1, 1, -1, 100]),
                      "div": draw.choice([1, 1, 3]), **({"name": draw.choice(["used", "x", "value"])} if draw.random() < 0.1 else {})} for name in dimensions],
        }
    charts["test.b"]["name"] = "pretty"

    conf = "[health]\n"
    for name, value in {
        "default repeat warning": duration(draw), "default repeat critical": duration(draw), "run at least every": f"{draw.choice([1, 4, 10, 60])}s",
        "enabled alarms": draw.choice(["!one *", "t* f*", "*"]), "postpone alarms during hibernation for": duration(draw),
        "use summary for notifications": draw.choice(["yes", "no"]), "script to execute on alarm": draw.choice(["/bin/true", "/bin/false"]),
        "in memory max health log entries": draw.choice([10, 50, 1000]), "health log retention": draw.choice(["1h", "5d"]),
    }.items():
        if draw.random() < 0.3:
            conf += f"    {name} = {value}\n"

    start = {"do": "start", "labels": labels(draw), "history": draw.choice([3600, 3600, 60])}
    nodes = {node: draw.sample(CHARTS, draw.randint(1, 3)) for node in draw.sample(NODES, draw.choice([0, 0, 0, 1, 2]))}
    runs = [Run(draw, charts, nodes).steps(start)]
    if draw.random() < 0.4:
        runs[0][0] = {**start, "save": True}
        if draw.random() < 0.3:
            runs[0].append({"do": "crash"})
        runs.append(Run(draw, charts, nodes).steps({**start, "at": 1_700_000_000 + draw.choice([2000, 100_000]), "restart": True}))
    return runs, {"a.conf": alert_file(draw), "b.conf": alert_file(draw)}, conf


def is_replayed(steps):
    """Can the engine alone run them again? It has one node and no charts that go between messages, and wants the log at the end."""
    return not any(step["do"] in ("node", "crash", "free_when_told") for step in steps)


def digest(trace):
    return hashlib.sha256(trace.read_bytes()).hexdigest()[:16]


def stored():
    """The name of each stored scenario, with the digests of its runs."""
    return {f"{seed} {number}": digests for seed, number, *digests in map(str.split, DIGESTS.read_text().splitlines())}


def store(agent, engine="c", count=400):
    def line(name):
        runs, alerts, conf = scenario(random.Random(name))
        with tempfile.TemporaryDirectory() as root:
            digests = [digest(player.play(Path(agent).resolve(), Path(root), steps, alerts, conf, engine)) for steps in runs]
        return " ".join([name, *digests]) + "\n"

    with concurrent.futures.ThreadPoolExecutor(6) as pool:
        DIGESTS.write_text("".join(pool.map(line, (f"stored {number}" for number in range(count)))))


if __name__ == "__main__":
    store(*sys.argv[1:])
