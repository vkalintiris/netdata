# SPDX-License-Identifier: GPL-3.0-or-later
"""Builds a scenario that drives the alerts of some alert files through their statuses.

Every rule gets a chart that it attaches to, with the dimensions that its lookup and its expressions name. Time is cut
in phases, most of them as long as the longest window of the rules. In each phase every dimension has one value, drawn
from the numbers that the expressions compare with and from their surroundings. The same seed gives the same scenario.
"""

import json
import math
import random
import re

START = 1_700_000_000
INSTANCES = 2  # charts per template
SLOW = 600     # rules evaluated this rarely get a scenario of their own: they need phases of hours
VARIABLE = re.compile(r"\$\{([^}]*)\}|\$([A-Za-z_][A-Za-z0-9_.]*)")
# a number, or a product of numbers such as 7 * 24 * 60 * 60
NUMBER = re.compile(r"(?<![\w.$])\d+(?:\.\d+)?(?:\s*\*\s*\d+(?:\.\d+)?)*")
ENGINE_NAMES = {"this", "now", "after", "before", "status", "REMOVED", "UNDEFINED", "UNINITIALIZED", "CLEAR", "WARNING",
                "CRITICAL", "last_collected_t", "update_every"}


class Rule:
    def __init__(self, text):
        parsed = json.loads(text)
        rule = parsed["rules"][0]
        config = rule["config"]
        lookup = config["value"]["database_lookup"]
        self.name = parsed["name"]
        self.enabled = rule["enabled"]
        self.template = rule["type"] == "template"
        self.on = config["match"]["on"]
        self.host_labels = config["match"]["host_labels"]
        self.chart_labels = config["match"]["instance_labels"]
        self.window = abs(lookup["after"]) + abs(lookup["before"])
        self.lookup_dimensions = lookup["dimensions"] if lookup["after"] else ""
        self.every = config["value"]["update_every"]
        conditions = config["conditions"]
        self.warn, self.crit = conditions["warning_condition"], conditions["critical_condition"]
        self.expressions = " ".join(e for e in (config["value"]["calculation"], self.warn, self.crit) if e)

    def attaches(self):
        """False for a rule that is switched off, or that asks for a label with 'name=!*': such a rule waits for the user."""
        return self.enabled and not any(all(p.startswith("!") for p in patterns)
                                        for text in (self.host_labels, self.chart_labels)
                                        for patterns in patterns_of(text).values())

    def variables(self):
        return [a or b for a, b in VARIABLE.findall(self.expressions)]


def matching(patterns):
    """A text that a list of simple patterns accepts: the text of the first positive one, wildcards made 'x'."""
    for pattern in patterns:
        if not pattern.startswith("!"):
            return pattern.replace("*", "x")
    return "x"


def patterns_of(text):
    """Label name to patterns, from the text of a rule: 'name=pattern pattern other=pattern'."""
    values = {}
    name = None
    for word in ("" if text == "*" else re.sub(r"\s*=\s*", "=", text)).split():
        if "=" in word:
            name, word = word.split("=", 1)
        values.setdefault(name, []).append(word)
    return values


def labels(text):
    """Labels that a rule accepts."""
    return {name: matching(patterns) for name, patterns in patterns_of(text).items()}


def groups(rules):
    """Rules that can share a scenario, with the labels of the host that they accept."""
    found = {}
    for rule in rules:
        host_labels = {"_os": "linux", **labels(rule.host_labels)}
        key = rule.every >= SLOW, tuple(sorted(host_labels.items()))
        found.setdefault(key, (host_labels, []))[1].append(rule)
    return list(found.values())


def dimension_names(rule, alerts):
    names = [n.strip() for n in re.split(r"[,|]", rule.lookup_dimensions or "") if n.strip()]
    # the names that are excluded are there too: a lookup that ignores the exclusion gives another value
    names = [n.lstrip("!").replace("*", "x") for n in names]
    for variable in rule.variables():
        if variable in ENGINE_NAMES or variable in alerts or "." in variable:
            continue
        names.append(re.sub(r"(_raw|_last_collected_t)$", "", variable))
    return names


class Chart:
    def __init__(self, id, context, chart_labels):
        self.id, self.context, self.labels = id, context, chart_labels
        self.dimensions, self.rules = [], []

    def add(self, rule, names):
        self.rules.append(rule)
        self.dimensions += [n for n in dict.fromkeys(names) if n not in self.dimensions]

    def finish(self):
        text = " ".join(r.expressions for r in self.rules)
        self.dimensions = self.dimensions or ["value"]
        numbers = sorted({math.prod(float(n) for n in product.split("*")) for product in NUMBER.findall(text)})
        numbers += [n * float(d) for d in set(re.findall(r"/\s*(\d+)", text)) for n in numbers]
        self.scale = 1 if "_raw" in text or all(n == int(n) for n in numbers) else 1000
        self.every = max(1, min(min(r.every, r.window // 10 if r.window else r.every, 60) for r in self.rules))
        self.uses_time = "$now" in text
        # an alert on the age of the last sample needs a chart that stops for that long
        self.stops_for = int(2 * max(numbers, default=0)) * self.every if "last_collected_t" in text else 0
        self.shares = [n for n in numbers if 0 < n <= 100] or [50]
        self.numbers = sorted({0, 1, 1000, 1_000_000} | {v for n in numbers for v in
                                                         (n, n - 1, n + 1, n * 0.9, n * 1.1, n / 2, n * 2) if v >= 0})

    def values(self, draw, now):
        """The value of each dimension for one phase; None: the chart is not collected."""
        count = len(self.dimensions)
        kind = draw.choice(("stopped", "one", "share", "share", "total", "same", "any", "any", "any", "any"))
        if kind == "stopped":
            return dict.fromkeys(self.dimensions)
        if self.uses_time and draw.random() < 0.5:
            chosen = [now + draw.choice((1, -1)) * draw.choice(self.numbers) for _ in range(count)]
        elif kind == "one":
            chosen = [0] * count
            chosen[draw.randrange(count)] = draw.choice(self.numbers)
        elif kind in ("share", "total"):  # one dimension is a part of a hundred, the rest is in another one
            share = min(100, max(0, draw.choice(self.shares) + draw.choice((-1, 1, 3))))
            chosen = [0] * count
            chosen[draw.randrange(count)] = 100 - share
            chosen[draw.randrange(count)] = share
            if kind == "total":  # and one more is the sum of the others
                total = draw.randrange(count)
                chosen[total] = sum(chosen) - chosen[total]
        elif kind == "same":
            chosen = [draw.choice(self.numbers)] * count
        else:
            chosen = [draw.choice(self.numbers) for _ in range(count)]
        return {d: int(v * self.scale) for d, v in zip(self.dimensions, chosen)}


def charts(rules):
    alerts = {r.name for r in rules}
    found = {}
    for rule in rules:
        wanted = labels(rule.chart_labels)
        for instance in range(INSTANCES if rule.template else 1):
            key = (rule.template, rule.on, instance, tuple(sorted(wanted.items())))
            if key not in found:
                found[key] = Chart(f"drive.c{len(found)}", rule.on, {**wanted, "instance": str(instance)}) \
                    if rule.template else Chart(rule.on, f"context.of.{rule.on}", wanted)

    for rule in rules:
        for chart in found.values():
            if rule.on in (chart.context, chart.id):
                chart.add(rule, dimension_names(rule, alerts))
        for variable in rule.variables():  # context.dimension of another chart
            if variable.count(".") >= 2:
                context, name = variable.rsplit(".", 1)
                others = [c for c in found.values() if context in (c.context, c.id)]
                if not others:
                    others = [Chart(f"drive.c{len(found)}", context, {})]
                    found[context] = others[0]
                for chart in others:
                    chart.add(rule, [name])

    for chart in found.values():
        chart.finish()
    return list(found.values())


def scenario(rules, host_labels, seed, phases):
    """The steps of a scenario for rules that accept host_labels."""
    draw = random.Random(seed)
    placed = charts(rules)
    slowest = max(r.every for r in rules)
    longest = max(r.window for r in rules)
    shortest = min((r.window for r in rules if r.window), default=0)
    full = max(longest + 3 * slowest, max(c.stops_for for c in placed))
    burst = min(full, shortest + 2 * slowest)  # longer than the short windows, a part of the long ones

    yield {"do": "start", "at": START, "labels": host_labels,
           "history": max(256, 2 * longest // min(c.every for c in placed))}
    for chart in placed:
        yield {"do": "chart", "id": chart.id, "context": chart.context, "every": chart.every, "labels": chart.labels,
               "dims": [{"id": d, "div": chart.scale} for d in chart.dimensions]}
    now = START
    for _ in range(phases):
        kind = draw.choice(("full", "full", "full", "burst", "growing"))
        values = {c.id: c.values(draw, now) for c in placed}
        seconds = {"full": full, "burst": burst, "growing": slowest}[kind]
        # an alert may ask for a multiple of what it saw a moment ago, twice in a row
        for growth in (1, 10, 100, 1000) if kind == "growing" else (1,):
            yield {"do": "run", "n": seconds, "set": {chart: {d: v and v * growth for d, v in dims.items()}
                                                      for chart, dims in values.items()}}
            now += seconds
