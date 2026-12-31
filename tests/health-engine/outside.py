# SPDX-License-Identifier: GPL-3.0-or-later
"""What a run leaves outside of the engine: what its script was told, its tables, the answers of the API, the messages to Netdata Cloud, what the
configuration page saved, and the log about all this.

All of it as lines of text that are the same for each run: ids are random, so they are numbered as they come.
"""

import json
import re
import sqlite3
import uuid

import scenario

VERSION = re.compile(r"v\d+\.\d+\.\d+-\d+-\w+")
# The size of a chart in memory, and what only a build with DBengine or ML says.
OF_THE_BUILD = "rrd_memory_bytes", "multidb-disk-quota", "page-cache-size", "ml-info"
CURSOR = re.compile(r"(-?\d+\.\d+)\d{6}\.[0-9a-f-]{36}")
UUID = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
CONFIG = "/api/v1/config"
SILENCE = "/api/v1/manage/health"
EDIT = re.compile(r"action=(\w+)&id=health:alert:prototype:([^&]+)")
MICROSECONDS = re.compile(r'((?:"(?:created|modified)_ut":|^(?:created|modified)=)\d+)\d{6}\b', re.MULTILINE)
HASH = re.compile(rf'"hash":"{UUID.pattern}"')
# Who may see and edit an alert whose file is gone. The reference says that nobody may.
NOBODY = '"access":{"view":[],"edit":[]}'
AS_OTHERS = '"access":{"view":["signed-in","same-space","view-config"],"edit":["signed-in","same-space","commercial","edit-config"]}'
# The lines of the log about alert files, rules and the configuration page.
LOGGED = re.compile(r' level=(\w+) .*? msg="((?:Health configuration|HEALTH: alert|HEALTH DYNCFG|DYNCFG|CONFIG cannot open|CONFIG: Max|Ignoring unknown alarm option'
                    r'|Alert (?:lookup|data source)|failed to (?:parse|re-generate) expression).*)"$')
# What the web server adds to the answers of the configuration page and of functions. The reference does not have it, and it is not about alerts.
FOR_BROWSERS = "X-Content-Type-Options: nosniff\r\nContent-Security-Policy: sandbox\r\n"
TABLES = ["health_log", "health_log_detail", "alert_hash", "alert_hash_cloud", "alert_version", "alert_queue", "aclk_queue"]

# One file for each call, since many run at once. CRITICAL ends with an error, and the log has to say so.
RECORDER = """#!/bin/sh
printf '%s\\000' "$@" > "$0.$$"
[ "$9" != CRITICAL ] || exit 3
"""


def play(agent, root, steps, alerts, conf="", engine="rust", script=RECORDER, killed_when=None, rules=None):
    """Plays a scenario with a script that notes what it is told, and keeps the tables. Returns the trace.
    The path of the script is relative: hashes and lengths would depend on the directory of the run."""
    root.mkdir(parents=True, exist_ok=True)
    for told_before in root.glob("tell.*"):
        told_before.unlink()
    recorder = root / "tell"
    recorder.write_text(script)
    recorder.chmod(0o755)
    steps = list(steps)
    steps[0] = {**steps[0], "save": True}
    return scenario.play(agent, root, steps, alerts, f"{conf}\n[registry]\n    registry hostname = parent\n[health]\n    script to execute on alarm = ./{recorder.name}\n",
                         engine=engine, killed_when=killed_when, rules=rules)


def steady(value):
    """An answer of the API without what changes from run to run: the order of labels in memory and of members, the microseconds of a time,
    the version of the Agent and what depends on its build. The clock of a scenario can come to a second again. Then the microseconds of two events of it, and their order in
    the history, depend on how often the clock was read; `rows` looks at the order of neighbors."""
    if isinstance(value, dict):
        if value.get("name") == "ml" and "enabled" in value:
            value = {**value, "version": None}      # a capability, which only a build with ML has
        return {key: one // 1_000_000 if key in ("gi", "global_id", "created_ut", "modified_ut") else
                sorted(map(steady, one), key=str) if key == "labels" and isinstance(one, list) else steady(one)
                for key, one in value.items() if key not in OF_THE_BUILD and (key not in ("version", "v") or not str(one).startswith("v"))}
    if isinstance(value, list):
        if value and all(isinstance(one, str) for one in value):
            return sorted(map(steady, value))
        value = [steady(one) for one in value]
        for time in "gi", "global_id":
            if value and all(isinstance(one, dict) and time in one for one in value):
                value.sort(key=lambda event: (-event[time], UUID.sub("", json.dumps(event, sort_keys=True))))
    if isinstance(value, str) and VERSION.fullmatch(value):
        return "VERSION"
    if isinstance(value, str) and (cursor := CURSOR.fullmatch(value)):
        return cursor[1]
    return value


def answer(text):
    try:
        return steady(json.loads(text))
    except json.JSONDecodeError:
        return text


def raw(text):
    """An answer of the configuration, or a file that it saved: as it is, but for the microseconds of its times. The hash of a rule is not random, and stays."""
    return HASH.sub(lambda m: m[0].replace("-", ""), MICROSECONDS.sub(r"\1", text)).replace(NOBODY, AS_OTHERS)


def fields(data):
    """The fields of a message of Protocol Buffers in their order, as [number, kind, value]. None if it is not one. Without the lengths, since those
    of paths depend on the directory of the run. `encode` makes the same bytes of them, so messages with the same fields are the same."""
    at, found = 0, []

    def varint():
        nonlocal at
        value = shift = 0
        while at < len(data) and shift < 64:
            byte = data[at]
            at += 1
            value |= (byte & 127) << shift
            shift += 7
            if byte < 128:
                return value
        return None

    while at < len(data):
        key = varint()
        number, kind = (key >> 3, key & 7) if key else (0, 0)
        size = {0: 0, 1: 8, 5: 4}.get(kind)
        value = varint() if kind in (0, 2) else None
        if kind == 2:
            size = value
        if not number or size is None or (kind == 0 and value is None) or at + size > len(data):
            return None
        if kind:
            value = data[at:at + size]
            # an id may look like a message by chance, but a message has the small numbers of its fields
            inner = fields(value) if kind == 2 and value and min(value) < 32 else None
            value = value.decode("latin-1") if inner is None or encode(inner) != value else inner
            at += size
        found.append([number, kind, value])
    return found


def encode(message):
    """The bytes of a message whose `fields` these are."""
    def varint(n):
        data = bytearray()
        while n > 127:
            data.append(n & 127 | 128)
            n >>= 7
        return bytes((*data, n))

    data = b""
    for number, kind, value in message:
        data += varint(number << 3 | kind)
        if kind == 0:
            data += varint(value)
        else:
            value = encode(value) if isinstance(value, list) else value.encode("latin-1")
            data += (varint(len(value)) if kind == 2 else b"") + value
    return data


def message(data):
    """The fields of a message to Cloud. They say each byte of it."""
    found = fields(data)
    assert found is not None and encode(found) == data, f"not as Protocol Buffers are written: {data.hex()}"
    return found


def alert_states(answer):
    """What `aclk-state` says about the alerts of each node."""
    return [[node["hostname"], node["alert-sync-status"]] for node in json.loads(answer)["node-instances"]]


def traced(trace, kinds):
    for line in open(trace):
        if kinds and json.loads(line)["r"] not in kinds:
            continue
        if line.startswith(('{"r":"cloud",', '{"r":"cloud_state",', '{"r":"get",')):
            record = json.loads(line)
            if record["r"] == "cloud":
                record["fields"] = message(bytes.fromhex(record.pop("hex")))
            elif record["r"] == "cloud_state":
                record["answer"] = alert_states(record["answer"])
            else:
                if record.get("header") == FOR_BROWSERS:
                    del record["header"]
                record["answer"] = (raw if record["path"].endswith((CONFIG, SILENCE)) else answer)(record["answer"])
            line = json.dumps(record, sort_keys=True) + "\n"
        yield line


def told(root):
    """The arguments of each call of the script, in the order of the entries of the log."""
    calls = [path.read_bytes().decode("latin-1").split("\0")[:-1] for path in root.glob("tell.*")]
    # the number of the entry, and the time: a reminder has the number of its entry
    for call in sorted(calls, key=lambda call: (int(call[2]), int(call[5]), call)):
        yield "told " + json.dumps(call) + "\n"


def logged(root):
    """What the log says about the configuration, without the time and the request."""
    for line in open(root / "agent.log", encoding="utf-8", errors="surrogateescape"):
        if found := LOGGED.search(line):
            yield f"log {found[1]} {json.dumps(found[2])}\n"


def saved(root):
    """The files of the configuration page, which the next start reads. The id of the node is random."""
    for path in sorted((root / "lib/config").glob("*.dyncfg")):
        text = path.read_bytes().decode("utf-8", "surrogateescape")
        yield f"saved {path.name} {json.dumps(re.sub(r'(?m)^host=.*$', 'host=ID', raw(text)))}\n"


def rows(root):
    """The tables of alerts as the run left them. The hash of a definition is not random, and stays."""
    database = root / "state.db"
    if not database.exists():
        return
    with sqlite3.connect(f"file:{database}?mode=ro", uri=True) as db:
        db.text_factory = lambda text: text.decode("utf-8", "surrogateescape")
        for table in TABLES:
            cursor = db.execute(f"SELECT * FROM {table} ORDER BY rowid")
            names = [column[0] for column in cursor.description]
            before = {}
            for row in cursor:
                values = dict(zip(names, row))
                if "global_id" in values:
                    if before and before["unique_id"] + 1 == values["unique_id"] and before["when_key"] == values["when_key"]:
                        values["is_later"] = before["global_id"] < values["global_id"]
                    before = dict(values)
                for name, value in values.items():
                    if isinstance(value, bytes):
                        values[name] = value.hex() if "hash" in name or len(value) != 16 else str(uuid.UUID(bytes=value))
                    elif name == "global_id":
                        values[name] = value // 1_000_000
                yield f"{table} {json.dumps(values)}\n"


def everything(trace, root, kinds=()):
    """kinds: the records of the trace to look at, all if there are none."""
    ids = {}
    for lines in (traced(trace, kinds), told(root), rows(root), saved(root), logged(root)):
        for line in lines:
            yield UUID.sub(lambda m: ids.setdefault(m[0], f"id{len(ids)}"), line).replace(str(root), "ROOT")


def health_log(root):
    """What the Agent writes to its own log about each transition: people search it by these fields."""
    ids = {}
    for line in open(root / "agent.log", errors="replace"):
        if " source=health " in line:
            # The shell writes its errors into the same file. Which worker of the metadata thread saves is up to chance.
            line = re.sub(r" tid=\d+|(?<= thread=UV_WORKER)\[\d+\]", "", line[line.index("time="):])
            yield re.sub(r"(?<= alert_transition_id=)\w+", lambda m: ids.setdefault(m[0], f"id{len(ids)}"), line).replace(str(root), "ROOT")


def first_difference(want, got):
    """None if two runs left the same."""
    want, got = list(want), list(got)
    for number, (one, other) in enumerate(zip(want, got), 1):
        if one != other:
            at = next((i for i, (a, b) in enumerate(zip(one, other)) if a != b), min(len(one), len(other)))
            return f"line {number}, {one[:80]!r}\n  want ...{one[max(0, at - 100):at + 150]!r}\n  got  ...{other[max(0, at - 100):at + 150]!r}"
    if len(want) != len(got):
        return f"{len(want)} lines, and {len(got)}: {(want + got)[-1][:200]!r}"
    return None


def without_rules_for_what_is_off(runs, off=()):
    """A known difference: in the reference, new rules switch on an alert that somebody has switched off on the configuration page. A reload does so for a moment.
    So an alert that was off once is not updated any more, and is switched on before a reload. off: those that are off from the start. Their files can be damaged, and then
    nobody can switch them on: with one of them there is no reload."""
    from_start, off = off, set(off)
    for steps in runs:
        found = []
        for step in steps:
            asked = EDIT.search(step.get("query", "")) if step.get("path") == CONFIG else None
            if asked and asked[1] == "disable":
                off.add(asked[2])
            if asked and asked[1] == "update" and asked[2] in off:
                continue
            if step["do"] == "reload":
                if from_start:
                    continue
                found += [{"do": "get", "path": CONFIG, "query": f"action=enable&id=health:alert:prototype:{name}"} for name in sorted(off)]
            found.append(step)
        yield found


def play_on_both(agent, reference, root, runs, alerts, conf="", turns=False, off=()):
    """The runs of a scenario on this Agent and on the reference. Returns the first difference, and the last trace of the reference.
    turns: every other run is on the reference too, as when somebody goes back to an older Agent and comes again. off: the alerts that are switched off
    in the files that both find."""
    for number, steps in enumerate(without_rules_for_what_is_off(runs, off)):
        c = play(reference, root / "refc", steps, alerts, conf, engine="c")
        rust = play(*((reference, root / "rust", steps, alerts, conf, "c") if turns and number % 2 == 0 else (agent, root / "rust", steps, alerts, conf)))
        difference = first_difference(everything(c, root / "refc"), everything(rust, root / "rust"))
        if difference:
            return f"run {number}: {difference}", c
    return None, c
