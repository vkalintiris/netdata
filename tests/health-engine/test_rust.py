# SPDX-License-Identifier: GPL-3.0-or-later
"""The Rust engine (src/crates/health-engine) gives the same answers as the C engine on generated input.

The driver of the --reference runs the C code and records input and answer; `health-check` of the crate runs the Rust code on the same input.
"""

import random

import pytest

import random_engine
import scenario

NAMES = ["this", "green", "red", "greenish", "g", "a.b", "x:y", "unknown", "größe"]
SPACED = ["two words", "a-b", "$green"]
VALUES = [0, 1, -1, 2.5, 80, 95.5, 1e-8, 1e300, -1e300, "nan", "inf", "-inf", 0.00390625, 1234567.8912345]
OPERATORS = ["+", "-", "*", "/", "%", "&&", "||", "and", "OR", "==", "=", "!=", "<>", "<", "<=", ">", ">="]
OTHER = ["(", ")", "?", ":", "!", "not ", "abs(", "abs", "${", "}", "$", "#", ",", "&", "e", "."]
SPACES = ["", "", " ", " ", "  ", "\t"]


def number(draw):
    digits = lambda most: "".join(draw.choice("0123456789") for _ in range(draw.randint(1, most)))
    whole = draw.choice([digits(3), digits(3), digits(25), "0", ""])
    text = whole + (f".{digits(10)}" if draw.random() < 0.4 or not whole else draw.choice(["", "", "."]))
    if draw.random() < 0.2:
        text += draw.choice("eE") + draw.choice(["", "+", "-"]) + str(draw.randint(0, draw.choice([5, 330])))
    return draw.choice(["nan", "INF", "infinity", "null"]) if draw.random() < 0.05 else text


def operand(draw):
    if draw.random() < 0.5:
        return number(draw)
    name = draw.choice(NAMES)
    return f"${{{draw.choice(SPACED + [name])}}}" if draw.random() < 0.4 else f"${name} "


def tree(draw, depth):
    space = draw.choice(SPACES)
    kind = draw.random() if depth else 0
    if kind < 0.2:
        return operand(draw)
    if kind < 0.7:
        operator = draw.choice(OPERATORS)
        space = space or (" " if operator.isalpha() else "")
        return f"{tree(draw, depth - 1)}{space}{operator}{space}{tree(draw, depth - 1)}"
    if kind < 0.8:
        return f"({space}{tree(draw, depth - 1)}{space})"
    if kind < 0.9:
        return draw.choice(["-", "+", "!", "not ", "- "]) + tree(draw, depth - 1)
    if kind < 0.94:
        return f"abs{space}({tree(draw, depth - 1)})"
    return f"{tree(draw, depth - 1)}{space}?{space}{tree(draw, depth - 1)} :{space}{tree(draw, depth - 1)}"


def expression(draw):
    kind = draw.random()
    if kind < 0.15:  # tokens in any order
        parts = [draw.choice([operand(draw), draw.choice(OPERATORS), draw.choice(OTHER)]) for _ in range(draw.randint(1, 12))]
        text = "".join(part + draw.choice(SPACES) for part in parts)
    elif kind < 0.2:  # around the limit of the parser's stack
        opening = [draw.choice(["(", "(", "-", "!", "abs(", "1?", "1+(", "1?2:"]) for _ in range(draw.randint(20, 130))]
        closing = ")" * (sum("(" in part for part in opening) + draw.choice([0, 0, 0, -1, 1]))
        text = "".join(opening) + operand(draw) + closing
    else:
        text = tree(draw, draw.randint(0, 5))
        if draw.random() < 0.15:  # one character is lost, or one too many
            at = draw.randrange(len(text))
            text = text[:at] + draw.choice(["", draw.choice(OTHER)]) + text[at + draw.randint(0, 1):]

    step = {"do": "expression", "text": text, "values": {name: draw.choice(VALUES) for name in NAMES + SPACED if name != "unknown"}}
    if draw.random() < 0.3:
        step["constants"] = [[name, draw.choice(VALUES)] for name in draw.sample(["green", "red", "g"], 2)]
    return step


DURATIONS = ["10s", "-10m", "1h", "5", "0", "-1", "1.5m", "1h30m", "2 d", "1M", "3mo", "1w ago", "10sago", "5 ago", "2m 3 ago", "2m 3 ago x", "0.4999999999s", "never", "OFF",
             "1y", "100y", "-2147483648", "2147483647", "2147483648", "0.4999s", "0.5s", "-0.5s", "500ms", "3QUARTERS", "1e3", "x", "5x", "-",
             "- 5s", "10s-3s", "nan", "inf", "999999999999d", "1Hr", "7us", "+5m", "5minutesago x", "1microsecondsseconds"]
FLOATS = ["1", "1.5", "2", "0", "-1", "0.1", "1e2", "1e50", "1e-50", "nan", "inf", "x", "1.5x", "0x1.8p1", "0x", "1.00000017881393432617187501",
          "3.4028235e38", "3.4028236e38", ".5", "5.", "1e", "16777217"]
GROUPS = """average avg mean trimmed-mean trimmed-mean1 trimmed-mean5 trimmed-mean25 trimmed-median trimmed-median3 incremental_sum
    incremental-sum median percentile percentile25 percentile95 percentile99 min max sum stddev cv rsd coefficient-of-variation ses ema ewma des
    countif percentage-of-samples percentage-of-time number-of-flaps number-of-times extremes latest Average unknown""".split()
CONDITIONS = [">5", " > 5 ", "<=3.5", "<:2", ">:2", "!=0", "!:1", "!", "<>4", "==7", "=7", ":7", "5", "-5", "+.5", ".", "gap", "!=GAP", "null", "empty x",
              "previous", "<last", "lasting", "nan", "", " ", "> 1 2", "1. 5", ">1e3", "&", "99.12345678", "(1", "1e999", "=:1"]
WORDS = """absolute ABS absolute_sum absolute-sum min2max average min max sum null2zero percentage unaligned anomaly-bit match-ids
    match_ids match-names match_names nonzero foreach""".split()
DIMENSIONS = ["user", "user,system", "!a *", "all", "ALL", "", "a b c", "x foreach y", "x FOREACH max", "all foreach *", "a foreach of b", "*"]
PATTERNS = ["*", "!*", "!* *", "linux", "a=b", "a=b c=d", "!x *", "a = b", "* !*", "größe=1"]
TEXTS = ["System", "some text", "'quoted'", '"', "$family is ${label:x}", "%", "a \\ b", "größe", "tab\there", "\x01\x1f\x7f", "\udcff\udce4", "x" * 300, ":", "#1"]
OPTIONS = ["no-clear-notification", "No-Clear", "no-clear x", "x", "y" * 100 + "no-clear", "y" * 99 + " no-clear"]
RULE_NAMES = ["cpu", "10min_cpu_usage", "a b", " a  b ", "!x", "a,b", "a|b$c", "größe", "x\udcffy", "\udce4\udca4", "***", "_", "a\\b", "n" * 1100, "ö" * 600, "z" * 1023 + "ö"]


def rule_name(draw):
    """Often about as long as a name may be, with bytes that are no UTF-8."""
    parts = ["a", "b", " ", "_", "\t", "!", ",", "ö", "€", "\udcff", "\udcc3", "\udce2\udc82", "\udcf0"]
    name = "".join(draw.choice(parts) for _ in range(draw.randint(1, 12)))
    return "n" * draw.choice([0, 0, 1000, 1010, 1015, 1020]) + name


def lookup(draw):
    group = draw.choice(GROUPS)
    if draw.random() < 0.4:
        group += draw.choice(["", " "]) + f"({draw.choice(CONDITIONS)}" + draw.choice([")"] * 9 + [""])
    parts = [group, draw.choice(DURATIONS[:12] if draw.random() < 0.8 else DURATIONS + [""])]
    for _ in range(draw.randint(0, 4)):
        kind = draw.random()
        parts.append(f"{draw.choice(['at', 'AT', 'every'])} {draw.choice(DURATIONS)}" if kind < 0.3 else draw.choice(WORDS))
    if draw.random() < 0.6:
        parts.append(f"{draw.choice(['of', 'OF'])} {draw.choice(DIMENSIONS)}")
    return " ".join(parts)


def pairs(draw, keys, values):
    return " ".join(draw.choice([f"{draw.choice(keys)} {draw.choice(values)}", draw.choice(keys + ["x"])][:draw.choice([1, 1, 1, 2])])
                    for _ in range(draw.randint(1, 5)))


VALUES_OF = {
    "on": lambda draw: draw.choice(["system.cpu", "disk.io", "a b"]),
    **dict.fromkeys(["os", "hosts", "host labels", "plugin", "module", "chart labels"], lambda draw: draw.choice(PATTERNS)),
    **dict.fromkeys(["class", "component", "type", "units", "summary", "info", "exec", "to"], lambda draw: draw.choice(TEXTS)),
    "lookup": lookup,
    "every": lambda draw: draw.choice(DURATIONS),
    **dict.fromkeys(["green", "red"], lambda draw: draw.choice(FLOATS + ["12.345678901", "5 x"])),
    **dict.fromkeys(["calc", "warn", "crit"], lambda draw: expression(draw)["text"]),
    "delay": lambda draw: pairs(draw, ["up", "down", "DOWN", "max", "multiplier"], [draw.choice(DURATIONS + FLOATS) for _ in range(5)]),
    "options": lambda draw: draw.choice(OPTIONS),
    "repeat": lambda draw: pairs(draw, ["warning", "critical", "Critical", "off", "other"], DURATIONS),
    **dict.fromkeys(["families", "charts", "Charts", "unknown", ""], lambda draw: draw.choice(PATTERNS)),
}


def line_of(draw, key, value):
    if draw.random() < 0.1:
        key = draw.choice([key.upper(), key.replace(" ", " \t "), f" {key}"])
    text = f"{key}{draw.choice([':', ':', ': ', ' : ', ' ' * 8 + ': '])}{value}"
    if draw.random() < 0.1:  # goes on in the next line
        at = draw.randint(0, len(text))
        text = text[:at] + draw.choice(["\\\n", "\\ \n", "\\\n   ", "\\\\\n", "\\\n#", "\\\n\n"]) + text[at:]
    if draw.random() < 0.02:  # around the size of the buffer
        at = draw.randint(0, len(text))
        text = text[:at] + draw.choice([" ", "x", "\\\n", "\\"]) * draw.choice([1300, 4000, 4090, 4095, 4096, 8200]) + text[at:]
    if draw.random() < 0.03:
        at = draw.randint(0, len(text))
        text = text[:at] + draw.choice(["\0", "\udcff", "\r", "\v", ":", "#", "\\", "\n"]) + text[at:]
    return text


def alert_file(draw):
    lines = []
    if draw.random() < 0.1:
        lines.append(draw.choice(["on: system.cpu", "no colon", ":", "a:", "\\", "# comment \\"]))
    for _ in range(draw.randint(1, 12)):
        name = draw.choice([draw.choice(RULE_NAMES), rule_name(draw), *[f"alert_{draw.randint(1, 10 ** 6)}"] * 3])
        lines.append(line_of(draw, draw.choice(["alarm", "template"]), name))
        # what a good rule has, and then anything
        keys = [key for key in ("on", "lookup", "every", "calc", "warn", "crit") if draw.random() < 0.85]
        keys += draw.choices(list(VALUES_OF), k=draw.randint(0, 10))
        draw.shuffle(keys)
        for key in keys:
            value = VALUES_OF[key](draw)
            if key in ("calc", "warn", "crit") and draw.random() < 0.5:
                value = draw.choice(["$this", "$this > $green", "$this > (($status >= $WARNING) ? ($green) : (${red}))"])
            lines.append(line_of(draw, key, value))
            if draw.random() < 0.05:
                lines.append(draw.choice(["", "   ", "# comment", "  # x: \\", "no colon", ": x", "x:", "\\"]))
    return "\n".join(lines) + draw.choice(["\n", "\n", "", "\\", "\n\\", "\\\n"])


@pytest.mark.reference
def test_expressions(play_on_reference, health_check, pytestconfig):
    draw = random.Random(pytestconfig.getoption("--seed"))
    count = pytestconfig.getoption("--count")
    trace = play_on_reference([{"do": "start"}, *(expression(draw) for _ in range(count))], {"none.conf": "# no alerts\n"})
    assert scenario.compare(health_check, trace) >= count


@pytest.mark.reference
def test_stock_files(play_on_reference, health_check):
    names = [path.name for path in scenario.STOCK_ALERTS.glob("*.conf")]
    trace = play_on_reference([{"do": "start"}], scenario.stock(*names))
    assert scenario.compare(health_check, trace) > 500


@pytest.mark.reference
def test_random_files(play_on_reference, health_check, pytestconfig):
    draw = random.Random(pytestconfig.getoption("--seed"))
    count = pytestconfig.getoption("--count") // 100
    trace = play_on_reference([{"do": "start"}], {f"{n}.conf": alert_file(draw) for n in range(count)})
    assert scenario.compare(health_check, trace) > count


@pytest.mark.reference
@pytest.mark.parametrize("part", range(8))
def test_random_engines(play, health_check, pytestconfig, part):
    if not pytestconfig.getoption("--reference"):
        pytest.skip("no --reference given")
    seed = pytestconfig.getoption("--seed")
    count = pytestconfig.getoption("--count") // 200
    assert count >= 8, "nothing would be played"
    for number in range(part, count, 8):
        name = f"{seed} {number}"
        runs, alerts, conf = random_engine.scenario(random.Random(name))
        trace = None
        for steps in runs:
            compare = trace is None or not waiting(trace, steps[0]["at"])
            try:
                trace = play(steps, alerts, conf, replay=random_engine.is_replayed(steps), place=str(number), compare=compare)
            except (AssertionError, RuntimeError) as error:
                pytest.fail(f"scenario '{name}': {error}")


def waiting(trace, start):
    """The messages that still wait at the next start, because the clock was set back. The C engine could lose one, see below."""
    entries = list(scenario.records(trace, "entry"))
    done = {r["e"] for r in scenario.records(trace, "notify")} | {r.get("replaces") for r in entries}
    return {r["e"] for r in entries if r["to"] == "REMOVED" and r["delay_until"] > start} - done


def test_waiting_after_the_clock_is_set_back(play):
    """Two charts are deleted right before the Agent ends, and the messages about their alerts are due only after the next start. Both are sent. The C engine
    looked for them only up to the first entry that is older than both, here that of `test.b`, and lost one."""
    def values(n, **charts):
        return {"do": "run", "n": n, "set": {f"test.{id}": {"value": value} for id, value in charts.items()}}

    def free(ids):
        return [{"do": "free", "chart": f"test.{id}"} for id in ids]

    charts = [{"do": "chart", "id": f"test.{id}", "context": "test.context", "dims": [{"id": "value"}]} for id in "abc"]
    rule = {"a.conf": "template: one\non: test.context\ncalc: $value\nevery: 10s\nwarn: $this > 50\n"}
    first = play([{"do": "start", "at": 1_700_001_000, "save": True}, *charts, values(30, a=100, b=100, c=100), *free("b"), values(30, a=100, c=100), *free("ac")], rule, replay=False, compare=False)
    expected = waiting(first, 1_700_000_900)
    second = play([{"do": "start", "at": 1_700_000_900, "restart": True}, {**charts[0], "id": "test.d", "context": "test.other"}, values(300, d=1)], rule, replay=False, compare=False)
    assert len(expected) == 2 and {r["e"] for r in scenario.records(second, "notify")} == expected


STORED = random_engine.stored()
assert len(STORED) == 400


@pytest.mark.parametrize("part", range(8))
def test_random_engines_as_stored(play, part):
    """The same runs without a reference: random_engine.py has stored what they gave with the C engine."""
    for name in list(STORED)[part::8]:
        runs, alerts, conf = random_engine.scenario(random.Random(name))
        for steps, digest in zip(runs, STORED[name], strict=True):
            if random_engine.digest(play(steps, alerts, conf, replay=random_engine.is_replayed(steps), place=name)) != digest:
                pytest.fail(f"scenario '{name}' is not as with the C engine; compare it with a --reference")
