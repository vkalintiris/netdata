# SPDX-License-Identifier: GPL-3.0-or-later
"""The Rust engine (src/crates/health-engine) gives the same answers as the C engine on generated input.

The driver runs the C code and records input and answer; `health-check` of the crate runs the Rust code on the same input.
"""

import random
import subprocess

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


def test_expressions(play, health_check, pytestconfig):
    draw = random.Random(1)
    count = pytestconfig.getoption("--count")
    trace = play([{"do": "start"}, *(expression(draw) for _ in range(count))], {"none.conf": "# no alerts\n"})
    result = subprocess.run([health_check, trace], capture_output=True, text=True)
    assert result.returncode == 0, result.stdout[-4000:] + result.stderr[-4000:]
    assert f"{count} compared" in result.stdout
    trace.unlink()
