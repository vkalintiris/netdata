# SPDX-License-Identifier: GPL-3.0-or-later
"""Who reads and changes the alerts of health.d (API, configuration page, Netdata Cloud) gets the same from this Agent and from the reference.

Random runs of the engine, with requests, edits and messages to Cloud between their steps. Ids are random, so they are numbered as they come.
"""

import json
import random
import re
from pathlib import Path

import pytest

import random_engine
import scenario

UUID = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
PROTOTYPE = "health:alert:prototype"


def get(path, query="", **more):
    return {"do": "get", "path": path, "query": query, **more}


READS = [
    get("/api/v1/alarms", "all"), get("/api/v1/alarms"), get("/api/v1/alarms_values", "all"), get("/api/v1/alarms_values"), get("/api/v1/alarm_count"),
    get("/api/v1/alarm_count", "status=WARNING"), get("/api/v1/alarm_log"), get("/api/v1/alarm_log", "after=1000000010"),
    get("/api/v1/alarm_variables", "chart=test.a"), get("/api/v1/variable", "chart=test.a&variable=value"), get("/api/v1/manage/health", "cmd=LIST"),
    get("/api/v3/alerts", "options=summary,values,instances,minify"), get("/api/v3/alerts", "options=summary,minify&status=raised"),
    get("/api/v3/alerts", "options=instances,minify&status=clear,undefined&alert=t*"), get("/api/v3/alerts", "options=summary,values&scope_contexts=test.d*"),
    get("/api/v3/alert_transitions", "last=50&options=minify"), get("/api/v3/alert_transitions", "last=3&f_status=WARNING,CRITICAL"),
    get("/api/v3/alert_transitions", "last=100&anchor_gi=1700000100000000"), get("/api/v1/config", "action=tree&path=/health/alerts/prototypes"),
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


def readers(draw, steps, payloads):
    """The steps with more between them, from the first samples on."""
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
            found += draw.sample(READS, 3)
        if payloads and draw.random() < 0.3:
            found += [edit(draw, payloads) for _ in range(draw.choice([1, 1, 2]))]
        if clouded and draw.random() < 0.4:
            found.append(cloud(draw))
    return found + READS + [{"do": "cloud", "what": "version"}] * clouded


def steady(value):
    """An answer of the API without what changes from run to run: the order of labels in memory and of members, and the microseconds of a time."""
    if isinstance(value, dict):
        return {key: one // 1_000_000 if key in ("gi", "created_ut", "modified_ut") else steady(one) for key, one in value.items()}
    if isinstance(value, list):
        return sorted(value) if value and all(isinstance(one, str) for one in value) else [steady(one) for one in value]
    return value


def normal(trace, root):
    """The lines of a trace, the same for each run: ids are numbered as they come. Messages to Cloud have the length of a path, so the
    directories of two runs have names of the same length."""
    ids = {}
    for line in open(trace):
        if line.startswith(('{"r":"cloud",', '{"r":"get",')):
            record = json.loads(line)
            if record["r"] == "cloud":
                record["hex"] = bytes.fromhex(record["hex"]).decode("latin-1")
            elif record["answer"][:1] in "{[":
                record["answer"] = steady(json.loads(record["answer"]))
            line = json.dumps(record, sort_keys=True) + "\n"
        yield UUID.sub(lambda m: ids.setdefault(m[0], f"id{len(ids)}"), line).replace(str(root), "ROOT")


@pytest.mark.reference
@pytest.mark.parametrize("part", range(8))
def test_random_readers(pytestconfig, tmp_path, part):
    if not pytestconfig.getoption("--agent") or not pytestconfig.getoption("--reference"):
        pytest.skip("needs --agent and --reference")
    agent, reference = (Path(pytestconfig.getoption(name)).resolve() for name in ("--agent", "--reference"))
    seed = pytestconfig.getoption("--seed")
    failed = []
    for number in range(part, pytestconfig.getoption("--count") // 200, 8):
        draw = random.Random(f"readers {seed} {number}")
        runs, alerts, conf = random_engine.scenario(draw)
        root = tmp_path / str(number)
        rules = scenario.play(reference, root / "rules", [{"do": "start"}], {"c.conf": random_engine.alert_file(draw), **alerts}, engine="c")
        payloads = [(json.loads(r["text"])["name"], r["text"]) for r in scenario.records(rules, "config")]
        payloads = [(name, text) for name, text in payloads if name]
        for steps in runs:
            steps = readers(draw, steps, payloads)
            c = scenario.play(reference, root / "refc", steps, alerts, conf, engine="c")
            rust = scenario.play(agent, root / "rust", steps, alerts, conf)
            for at, (want, got) in enumerate(zip(normal(c, root / "refc"), normal(rust, root / "rust"), strict=True), 1):
                if want != got:
                    failed.append((number, at, want[:300], got[:300]))
                    break
    assert not failed, "\n".join(map(str, failed[:5]))
