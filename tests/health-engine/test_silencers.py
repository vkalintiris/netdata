# SPDX-License-Identifier: GPL-3.0-or-later
"""What users silence or disable with /api/v1/manage/health: the answers, the file that keeps it, and what an Agent reads from files of others.

Fixed cases are compared with outside/silencers-{commands,files}.txt, random ones with a --reference. That the engine then keeps silent is in scenarios/silencers and in the
random runs of random_engine.py.
"""

import json
import random
import re
from pathlib import Path

import pytest

import outside
from test_behaviors import alert
from test_outside import chart, check_all, left, values
from test_reference_readers import agents, get  # noqa: F401 (agents is a fixture)

FILE = "lib/health.silencers.json"
TOKEN = "health-trace"
LOGGED = re.compile(r' level=(\w+) .*? msg="((?:Cannot (?:open the file|read health silencers|parse health silencers)|Parsed health silencers|Silencer changes).*)"$')
RULES = [alert("one", "calc: $value", "every: 1s", "warn: $this > 5"), alert("two", "calc: $value", "every: 1s", "warn: $this > 5")]


def manage(query, token=TOKEN):
    return get(outside.SILENCE, query, **({} if token is None else {"token": token}))


LIST = manage("cmd=LIST")

COMMANDS = {
    "each command": ["cmd=LIST", "cmd=SILENCE ALL", "cmd=LIST", "cmd=SILENCE", "cmd=LIST", "cmd=DISABLE ALL", "cmd=LIST", "cmd=DISABLE", "cmd=LIST", "cmd=RESET", "cmd=LIST"],
    "each name": ["cmd=SILENCE&alarm=one", "cmd=DISABLE&chart=test.a", "context=test.*", "hosts=*", "template=two", "cmd=LIST"],
    "all and a list": ["cmd=SILENCE&alarm=one", "cmd=SILENCE ALL", "cmd=LIST", "alarm=two", "cmd=LIST"],
    "the letters of names": ["ALARM=one&Chart=a&conTEXT=b&HOSTS=c", "CMD=RESET", "cmd=reset", "cmd=LIST"],
    "without a command": ["alarm=one", "cmd=LIST", "cmd=SILENCE", "cmd=LIST"],
    "without a selector": ["cmd=SILENCE", "cmd=DISABLE", "cmd=LIST"],
    "commands together": ["cmd=SILENCE&cmd=LIST", "cmd=LIST&alarm=one", "cmd=LIST", "alarm=two&cmd=RESET&chart=x", "cmd=LIST&cmd=LIST", "cmd=RESET&cmd=DISABLE ALL", "cmd=LIST"],
    "a name twice": ["cmd=SILENCE&alarm=one&alarm=two&chart=a&chart=b", "cmd=LIST"],
    "without a value": ["", "&&&", "cmd", "cmd=", "alarm=", "alarm", "=one", "==alarm==one", "alarm==one", "cmd==SILENCE", "x=y", "chart=a=b", "cmd=LIST"],
    "patterns": ["cmd=SILENCE&alarm=!one *&chart=a\\ b,c|d&hosts= * ", 'context="quoted"\ttab', "chart=caf\u00e9 \u4e16", "cmd=LIST"],
    "spaces": ["cmd= SILENCE", "cmd=SILENCE ", "cmd=SILENCE  ALL", "cmd=SILENCE+ALL", " cmd=SILENCE", "alarm =x", "cmd=LIST"],
    "many": [*(f"alarm=a{n}" for n in range(20)), "cmd=LIST"],
}

TEXTS = {
    "empty": "",
    "space": " \n",
    "no JSON": "silence all",
    "cut off": '{"all":true,"type":"SILENCE","silencers":[{"alarm":"one"}',
    "more after it": '{"all":true,"type":"SILENCE"} x',
    "null": "null",
    "text": '"SILENCE"',
    "a list": '[{"alarm":"one"},{"type":"SILENCE"}]',
    "nothing": "{}",
    "flag as a number": '{"all":1,"type":"SILENCE","silencers":[]}',
    "flag as a text": '{"all":"true","type":"SILENCE","silencers":[]}',
    "any flag": '{"other":true,"type":"DISABLE"}',
    "flags, the last one": '{"all":true,"all":false,"type":"DISABLE","type":"SILENCE"}',
    "type in small letters": '{"all":true,"type":"silence"}',
    "type None": '{"all":false,"type":"None","silencers":[{"alarm":"one"}]}',
    "type after None": '{"type":"SILENCE","all":true,"type":"None"}',
    "type is no text": '{"all":true,"type":5}',
    "two selectors": '{"all":false,"type":"SILENCE","silencers":[{"alarm":"one"},{"chart":"test.a","hosts":"*"}]}',
    "an empty selector": '{"all":false,"type":"SILENCE","silencers":[{}]}',
    "an empty pattern": '{"all":false,"type":"SILENCE","silencers":[{"alarm":""}]}',
    "a template": '{"all":false,"type":"SILENCE","silencers":[{"template":"one"}]}',
    "names in capitals": '{"all":false,"type":"SILENCE","silencers":[{"ALARM":"one","Hosts":"*"}]}',
    "unknown names": '{"all":false,"type":"SILENCE","silencers":[{"alert":"one","x":null}],"y":{"alarm":"two"}}',
    "a name twice": '{"all":false,"type":"SILENCE","silencers":[{"alarm":"one","alarm":"two"}]}',
    "a pattern is no text": '{"all":false,"type":"SILENCE","silencers":[{"alarm":5,"chart":null,"hosts":["a"],"context":{"alarm":"x"}}]}',
    "another list": '{"type":"SILENCE","other":[{"alarm":"one"}],"silencers":["a",[{"alarm":"two"}],7]}',
    "a flag in a selector": '{"all":false,"type":"SILENCE","silencers":[{"alarm":"one","all":true}]}',
    "a type in a selector": '{"all":true,"type":"SILENCE","silencers":[{"alarm":"one","type":"DISABLE"}]}',
    "names outside": '{"alarm":"one","type":"SILENCE"}',
    "escapes": '{"type":"SILENCE","silencers":[{"alarm":"a\\u0041\\n\\"\\\\\\/ \\u00e9","chart":"a\\u0000b"}]}',
    "comment": '/* why */{"all":true,"type":"SILENCE"}',
    "comment at the end": '{"all":true,"type":"SILENCE"} // why',
    "comment without an end": '{"all":true,"type":"SILENCE"} /* why',
    "a slash at the end": '{"all":true,"type":"SILENCE"}/',
    "null and more": "null\n",
    "a number": "5",
    "a directory": None,
    "single quotes": "{'all':true,'type':'SILENCE'}",
    "comma at the end": '{"all":true,"type":"SILENCE",}',
    "with a mark": '\ufeff{"all":true,"type":"SILENCE"}',
    "10000 bytes": '{"all":true,"type":"SILENCE"}'.ljust(10000),
    "deep": '{"type":"SILENCE","silencers":' + "[" * 40 + '{"alarm":"one"}' + "]" * 40 + "}",
}


def what_is_kept(root):
    path = root / FILE
    yield f"file {json.dumps(path.read_bytes().decode('utf-8', 'surrogateescape')) if path.is_file() else None}\n"


def logged(root):
    for line in open(root / "agent.log", encoding="utf-8", errors="surrogateescape"):
        if found := LOGGED.search(line):
            yield f"log {found[1]} {json.dumps(found[2])}\n".replace(str(root), "ROOT")


def talk(program, root, engine, queries):
    """The answers to queries, the file after them, and what the next run reads from it."""
    root.mkdir(parents=True)
    found = left(program, root, engine, [[chart(), *map(manage, queries), values(11, a=9)]], RULES, {"get"})
    found += [*logged(root), *what_is_kept(root)]
    found += outside.everything(outside.play(program, root, [{"do": "start", "restart": True, "at": 1_000_200_000}, chart(), LIST, values(11, a=9)], {}, engine=engine), root, {"get"})
    return [*found, *logged(root), *what_is_kept(root)]


def read(program, root, engine, text):
    """What an Agent makes from a file that it finds, and what it writes after the next change. Without a text there is a directory in its place."""
    path = root / FILE
    path.parent.mkdir(parents=True)
    if text is None:
        path.mkdir()
    else:
        path.write_text(text, encoding="utf-8", newline="")
    steps = [chart(), LIST, values(11, a=9), manage("alarm=last"), LIST]
    return [*left(program, root, engine, [steps], RULES, {"get"}), *logged(root), *what_is_kept(root)]


@pytest.mark.parametrize("how, cases", [(talk, COMMANDS), (read, TEXTS)], ids=["commands", "files"])
def test_as_stored(pytestconfig, tmp_path, how, cases):
    if not pytestconfig.getoption("--agent"):
        pytest.skip("needs --agent")

    def play(program, name, engine):
        found = []
        for number, (title, case) in enumerate(cases.items()):
            found += [f"# {title}\n", *how(Path(program).resolve(), tmp_path / name / str(number), engine, case)]
        return found

    check_all(pytestconfig, f"silencers-{'commands' if how is talk else 'files'}", play)


def test_who_may(pytestconfig, tmp_path):
    """Without the token of the Agent nothing changes, and nobody learns what is silenced."""
    if not (agent := pytestconfig.getoption("--agent")):
        pytest.skip("needs --agent")
    queries = [manage("cmd=SILENCE&alarm=one"), manage("cmd=RESET", None), manage("cmd=RESET", "health-trac"), manage("cmd=LIST", "health-trace2"), LIST]
    trace = outside.play(Path(agent).resolve(), tmp_path, [{"do": "start"}, *queries], {})
    answers = [json.loads(line) for line in open(trace) if line.startswith('{"r":"get",')]
    assert [one["code"] for one in answers] == [200, 403, 403, 403, 200]
    assert [one["answer"] for one in answers[1:4]] == ["Auth Error\n"] * 3
    assert json.loads(answers[4]["answer"])["silencers"] == [{"alarm": "one"}]


def test_many(pytestconfig, tmp_path):
    """Whatever Netdata saves, it reads again: long lists too, and each time in the same order."""
    if not (agent := pytestconfig.getoption("--agent")):
        pytest.skip("needs --agent")
    names = [f"alert{n}" for n in range(300)]
    lists = []
    for run, queries in enumerate([[manage(f"cmd=SILENCE&alarm={name}") for name in names], [], [], [manage("alarm=last")]]):
        trace = outside.play(Path(agent).resolve(), tmp_path, [{"do": "start", "restart": run > 0, "at": 1_700_000_000 + 1000 * run}, *queries, LIST], {})
        lists.append([one["alarm"] for one in json.loads(json.loads([line for line in open(trace) if line.startswith('{"r":"get",')][-1])["answer"])["silencers"]])
    assert (tmp_path / FILE).stat().st_size > 10_000
    assert sorted(lists[0]) == sorted(names)
    assert lists[1:] == [lists[0], lists[0], ["last", *lists[0]]]


def random_queries(draw):
    names = ["alarm", "chart", "context", "hosts", "template", "ALARM", "x"]
    commands = ["SILENCE", "DISABLE", "SILENCE ALL", "DISABLE ALL", "RESET", "LIST", "LIST", "nothing"]
    texts = ["one", "two", "test.a", "test.*", "*", "!one *", "a b", "", "caf\u00e9", '"', "\\", "=", "unit*"]

    def part():
        if draw.random() < 0.4:
            return f"cmd={draw.choice(commands)}"
        return f"{draw.choice(names)}={draw.choice(texts)}"

    return ["&".join(part() for _ in range(draw.randint(1, 4))) for _ in range(draw.randint(1, 12))]


def random_text(draw):
    """A file as Netdata writes it, damaged at random."""
    selectors = [{name: draw.choice(["one", "*", "", "a b"]) for name in draw.sample(["alarm", "chart", "context", "hosts", "template", "type", "all"], draw.randint(0, 3))}
                 for _ in range(draw.randint(0, 3))]
    text = json.dumps({"all": draw.random() < 0.5, "type": draw.choice(["SILENCE", "DISABLE", "None"]), "silencers": selectors}, indent=draw.choice([None, 4]))
    pieces = ["{", "}", "[", "]", ",", ":", '"', "true", "false", "null", "7", '"type"', '"SILENCE"', '{"alarm":"x"}', "\\", " ", "\n", "//", "/*", "*/"]
    for _ in range(draw.choice([0, 1, 1, 2, 4])):
        at = draw.randrange(len(text) + 1)
        text = text[:at] + draw.choice(["", draw.choice(pieces)]) + text[at + draw.randint(0, 3):]
    return text


def ends_in_comment(text):
    """json-c gives back an inner part of such a text, so C calls the file good; Rust refuses it."""
    rest = re.sub(r'''(?s:"(?:\\.|[^"\\])*"?|//[^\n]*\n|/\*.*?\*/)''', " ", text)
    return "//" in rest or "/*" in rest


@pytest.mark.reference
@pytest.mark.parametrize("how, make", [(talk, random_queries), (read, random_text)], ids=["commands", "files"])
def test_random(agents, pytestconfig, tmp_path, how, make):  # noqa: F811
    seed = pytestconfig.getoption("--seed")
    for number in range(12):
        case = make(random.Random(f"silencers {seed} {number}"))
        if how is read and ends_in_comment(case):
            continue
        want, got = (how(Path(program).resolve(), tmp_path / name / str(number), engine, case)
                     for program, name, engine in ((agents[1], "refc", "c"), (agents[0], "rust", "rust")))
        difference = outside.first_difference(want, got)
        assert not difference, f"seed {seed}, case {number}, {case!r}: {difference}"
