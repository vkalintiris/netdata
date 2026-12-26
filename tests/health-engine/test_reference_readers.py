# SPDX-License-Identifier: GPL-3.0-or-later
"""Who reads and changes the alerts of health.d (API, configuration page, Netdata Cloud) gets the same from this Agent and from the reference.

Random runs of the engine, with requests, edits and messages to Cloud between their steps. All that a run leaves is compared, see outside.py.
"""

import json
import random
from pathlib import Path

import pytest

import outside
import random_engine
import scenario

PROTOTYPE = "health:alert:prototype"


def get(path, query="", **more):
    return {"do": "get", "path": path, "query": query, **more}


# without `after`, the history of alerts is empty; the days before now, on the clock of the run
WINDOW = "after=-864000"

READS = [
    get("/api/v1/alarms", "all"), get("/api/v1/alarms"), get("/api/v1/alarms_values", "all"), get("/api/v1/alarms_values"), get("/api/v1/alarm_count"),
    get("/api/v1/alarm_count", "status=WARNING"), get("/api/v1/alarm_log"), get("/api/v1/alarm_log", "after=1000000010"),
    get("/api/v1/alarm_variables", "chart=test.a"), get("/api/v1/variable", "chart=test.a&variable=value"), get("/api/v1/manage/health", "cmd=LIST"),
    get("/api/v3/alerts", "options=summary,values,instances,minify"), get("/api/v3/alerts", "options=summary,minify&status=raised"),
    get("/api/v3/alerts", "options=instances,minify&status=clear,undefined&alert=t*"), get("/api/v3/alerts", "options=summary,values&scope_contexts=test.d*"),
    get("/api/v3/alert_transitions", f"{WINDOW}&last=50&options=minify"), get("/api/v3/alert_transitions", f"{WINDOW}&last=3&f_status=WARNING,CRITICAL"),
    get("/api/v3/alert_transitions", f"{WINDOW}&last=100&anchor_gi=1700000100000000"),
    get("/api/v3/alert_transitions", f"{WINDOW}&last=20&f_context=test.d0"), get("/api/v3/alert_transitions", f"{WINDOW}&last=20&alert=t*&options=mcp"),
    get("/api/v3/alert_transitions", f"{WINDOW}&last=10&options=rfc3339,long-keys,configurations"),
    get("/api/v1/alarm_log", "chart=test.a"), get("/api/v1/alarm_count", "status=RAISED"), get("/api/v1/alarm_count", "status=CLEAR&context=test.d0"),
    get("/api/v1/alarm_count", "status=UNDEFINED"), get("/api/v1/allmetrics", "format=shell"), get("/api/v1/charts"),
    get("/api/v1/badge.svg", "chart=test.b&alarm=two&refresh=auto"), get("/api/v1/badge.svg", "chart=test.a&alarm=none"), get("/api/v1/config", "action=tree&path=/health/alerts/prototypes"),
    get("/api/v1/badge.svg", "chart=test.a&alarm=one"), get("/api/v1/chart", "chart=test.a"),
]


def edit(draw, payloads):
    name, text = draw.choice(payloads)
    action = draw.choice(["update", "update", "update", "add", "remove", "remove", "enable", "disable", "get", "userconfig", "schema"])
    if action == "add":
        name = draw.choice([name, "added"])
        return get("/api/v1/config", f"action=add&id={PROTOTYPE}&name={name}", payload=text)
    more = {"payload": text} if action in ("update", "userconfig") else {}
    return get("/api/v1/config", f"action={action}&id={PROTOTYPE}:{name}" + (f"&name={name}" if action == "userconfig" else ""), **more)


def cloud(draw):
    what = draw.choice(["online", "online", "offline", "stream", "stream", "check", "configs"])
    versions = {"versions": [draw.choice([0, 1, 1_700_000_000])]} if what in ("stream", "check") and draw.random() < 0.3 else {}
    return {"do": "cloud", "what": what, **versions}


def readers(draw, steps, payloads, hashes):
    """The steps with more between them, from the first samples on."""
    reads = READS + ([get("/api/v3/alert_config", f"config={draw.choice(hashes)}")] if hashes else [])
    first = next(i for i, step in enumerate(steps) if step["do"] == "run")
    found = steps[:first + 1]
    if draw.random() < 0.8:
        found += [{"do": "cloud", "what": "know"}, {"do": "cloud", "what": "online"}, {"do": "cloud", "what": "stream"}]
        clouded = True
    else:
        clouded = False
    for step in steps[first + 1:]:
        found.append(step)
        if draw.random() < 0.4:
            found += draw.sample(reads, 3)
        if payloads and draw.random() < 0.3:
            found += [edit(draw, payloads) for _ in range(draw.choice([1, 1, 2]))]
        if clouded and draw.random() < 0.4:
            found.append(cloud(draw))
    return found + reads + [{"do": "cloud", "what": "version"}] * clouded


def one_after_another(runs):
    """Starts each run after the end of the one before, which may have slept past it. In a second that both have, the order of the transitions
    would be that of the microseconds, and these say how often an engine read the clock."""
    end = 0
    for steps in runs:
        start = max(steps[0].get("at", 1_700_000_000), end)
        end = start + 100 + sum(step.get("n", 1) for step in steps if step["do"] == "run")
        end += sum(max(step["seconds"], 0) for step in steps if step["do"] == "suspend")
        yield [{**steps[0], "at": start}, *steps[1:]]


@pytest.fixture
def agents(pytestconfig):
    if not pytestconfig.getoption("--agent") or not pytestconfig.getoption("--reference"):
        pytest.skip("needs --agent and --reference")
    return [Path(pytestconfig.getoption(name)).resolve() for name in ("--agent", "--reference")]


@pytest.mark.reference
@pytest.mark.parametrize("part", range(8))
def test_random_readers(pytestconfig, agents, tmp_path, part):
    agent, reference = agents
    seed = pytestconfig.getoption("--seed")
    failed, history, told = [], 0, 0
    count = pytestconfig.getoption("--count") // 200
    assert count >= 8, "nothing would be played"
    for number in range(part, count, 8):
        draw = random.Random(f"readers {seed} {number}")
        runs, alerts, conf = random_engine.scenario(draw)
        root = tmp_path / str(number)
        rules = scenario.play(reference, root / "rules", [{"do": "start"}], {"c.conf": random_engine.alert_file(draw), **alerts}, engine="c")
        payloads = [(json.loads(r["text"])["name"], r["text"]) for r in scenario.records(rules, "config")]
        payloads = [(name, text) for name, text in payloads if name]
        hashes = [r["hash"] for r in scenario.records(rules, "config")]
        difference, c = outside.play_on_both(agent, reference, root, [readers(draw, steps, payloads, hashes) for steps in one_after_another(runs)], alerts, conf)
        history += sum(len(json.loads(r["answer"]).get("transitions", [])) for r in scenario.records(c, "get") if "transitions" in r["path"])
        told += sum(1 for _ in outside.told(root / "refc"))
        if difference:
            failed.append(f"{number}, {difference}")
    assert not failed, "\n".join(failed[:5])
    assert history and told, "the history of alerts was empty in all runs, or no script was started"


@pytest.mark.reference
@pytest.mark.parametrize("part", range(4))
def test_there_and_back(pytestconfig, agents, tmp_path, part):
    """An older Agent and this one take turns on the same database. They leave there what the older one alone does."""
    played = 0
    for number in range(part, pytestconfig.getoption("--count") // 100, 4):
        draw = random.Random(f"turns {pytestconfig.getoption('--seed')} {number}")
        runs, alerts, conf = random_engine.scenario(draw)
        if len(runs) == 1:
            continue
        first, later = runs
        runs = [first, *([{**later[0], "at": 1_700_000_000 + 100_000 * turn}, *later[1:]] for turn in (1, 2, 3))]
        difference, _ = outside.play_on_both(*agents, tmp_path / str(number), [readers(draw, steps, [], []) for steps in one_after_another(runs)], alerts, conf, turns=True)
        assert not difference, f"{number}, {difference}"
        played += 1
    assert played, "nothing was played"
