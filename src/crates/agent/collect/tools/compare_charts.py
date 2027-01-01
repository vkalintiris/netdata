#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Compares the charts of the collectors of this crate with those of the C daemon on this host.

With --values it also compares what was stored of each dimension in the same seconds, and with --function the responses of
a Function over those seconds.

It starts the C daemon with directories and a port of its own and stops it at the end, runs the example `record` with the
same options, and prints every difference. It ends with 1 when there are any. Every chart that C has of a plugin of
collectors counts, also of modules that this crate does not collect at all: name with --off what is off on purpose.

Values are compared by their means over a window of --window seconds. The two programs read at different moments within a
second, so their windows may differ by one sample at each end, which moves a mean by at most the spread of the series over
the number of its points; this much is allowed, plus the part TOLERANCE of the larger mean. A Function is asked each
second by both: the ranges of a number must come within TOLERANCE of each other.

Use 0.05 as TOLERANCE. On a busy host it leaves a few differences of bursty series, which differ from run to run (those
of idlejitter are expected: each program measures its own delays), and it shows almost every factor of 2, most factors of
1.5 and half of those of 1.1. With 0.2, most factors of 1.1 pass.

With --recorded it starts nothing and compares a file that `record` wrote with a C daemon that ran at the same time and still
runs, also in another machine: --port is its port here and --database a copy of its `cache/netdata-meta.db`, with the
`-wal` beside it. So it is done for Windows. The clocks of the two machines do not matter.

The host prefix cannot point to a tree of fixtures: C takes a prefix only when its `proc` and `sys` are those of a kernel.
For fixtures use the options of the files, as below.

    cargo build --example record -p nd-collect
    tools/compare_charts.py --netdata .../usr/sbin/netdata --record target/debug/examples/record \\
        --option 'plugin:proc:/proc/net/wireless|filename to monitor|/some/file'
"""

import argparse
import contextlib
import ctypes
import json
import os
import re
import socket
import struct
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid

ALGORITHMS = ["absolute", "incremental", "percentage-of-incremental-row", "percentage-of-absolute-row"]
# the plugins of C that are not collectors of this crate
OFF = ["statsd", "profile", "enable running new plugins", "apps", "go.d", "netdata pulse"]
# the charts of C that are compared: those that collectors make
# C gives some charts of diskstats the plugin `proc`
PLUGINS = {"proc", "proc.plugin", "diskspace.plugin", "tc.plugin", "cgroups.plugin", "timex.plugin", "idlejitter.plugin",
           "windows.plugin"}
# as long as `record` takes them
SNAPSHOTS = 45
# what the data model of both puts into the name of a chart (`CHART_NAME` in nd-text); `record` writes names before that
IN_NAMES = {**dict.fromkeys(map(ord, "\"$%&'*+=?@^`|"), "_"), ord(","): ".", ord("\\"): "/"}
FIELDS = ["name", "context", "family", "title", "units", "plugin", "module", "priority", "type", "update_every"]


def configuration(where, port, options):
    sections = {
        "directories": {name: f"{where}/{name}" for name in ("config", "cache", "lib", "log", "web")},
        "db": {"db": "ram", "retention": "600"},
        # a daemon under test must not report its status to the outside
        "global": {"hostname": "compare", "crash reports": "off"},
        "web": {"bind to": f"127.0.0.1:{port}"},
        "ml": {"enabled": "no"},
        "health": {"enabled": "no"},
        "plugins": {name: "no" for name in OFF},
    }
    sections["directories"]["home"] = where
    for section, name, value in options:
        sections.setdefault(section, {})[name] = value
    lines = []
    for section, values in sections.items():
        lines.append(f"[{section}]")
        lines += [f"    {name} = {value}" for name, value in values.items()]
    return "\n".join(lines) + "\n"


def parse_configuration(text):
    options, section = {}, None
    for line in text.splitlines():
        line = line.strip().removeprefix("#").strip()
        if line.startswith("[") and line.endswith("]"):
            section = line[1:-1]
        elif section and " = " in line + " ":
            name, _, value = (line + " ").partition(" = ")
            options[section, name.strip()] = value.strip()
    return options


@contextlib.contextmanager
def daemon(netdata, options):
    with tempfile.TemporaryDirectory(prefix="compare.") as where, socket.socket() as probe:
        for name in ("config", "cache", "lib", "log", "web", "run"):
            os.mkdir(f"{where}/{name}")
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
        probe.close()
        path = f"{where}/config/netdata.conf"
        with open(path, "w", encoding="utf-8") as file:
            file.write(configuration(where, port, options))
        environment = {**os.environ, "DISABLE_TELEMETRY": "1", "NETDATA_RUN_DIR": f"{where}/run", "NETDATA_PIPENAME": f"{where}/run/pipe"}
        with open(f"{where}/out", "wb") as out:
            process = subprocess.Popen([netdata, "-D", "-c", path], env=environment, stdout=out, stderr=out)
        try:
            yield process, port, where
        finally:
            process.terminate()
            try:
                process.wait(60)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()


def get(port, path, token=None):
    headers = {"X-Netdata-Auth": f"Bearer {token}"} if token else {}
    request = urllib.request.Request(f"http://127.0.0.1:{port}{path}", headers=headers)
    with urllib.request.urlopen(request, timeout=10) as answer:
        return answer.read().decode()


def function(port, name, token):
    """The response of a Function, or what it failed with."""
    try:
        return json.loads(get(port, f"/api/v1/function?function={name}", token))
    except urllib.error.HTTPError as error:
        return {"status": error.code}


def bearer_token(where, port):
    """A token of the test daemon, for Functions that refuse who is not signed in. It is written where the daemon looks
    for them, signed as by `bearer_token_signature()`. None when the daemon takes neither form of the signature."""
    with open(f"{where}/lib/registry/netdata.public.unique.id", encoding="ascii") as file:
        host = uuid.UUID(file.read().strip())
    xxhash = ctypes.CDLL("libxxhash.so.0")
    xxhash.XXH3_64bits.restype = ctypes.c_uint64
    xxhash.XXH3_64bits.argtypes = [ctypes.c_char_p, ctypes.c_size_t]
    names = ["signed-in", "same-space", "anonymous-data", "sensitive-data"]
    access, admin, account = 1 | 2 | 8 | 16, 1, uuid.uuid4()
    created = int(time.time())
    expires = created + 3600
    os.makedirs(f"{where}/lib/bearer_tokens", exist_ok=True)
    # a daemon that GCC built leaves the access out of the hash
    for hashed in (0, access):
        token = uuid.uuid4()
        raw = (host.bytes + token.bytes + account.bytes + b"compare".ljust(64, b"\0")
               + struct.pack("=HB5xqq", hashed, admin, created, expires))
        with open(f"{where}/lib/bearer_tokens/{token}", "w", encoding="ascii") as file:
            json.dump({"version": 1, "host_uuid": str(host), "token": str(token), "cloud_account_id": str(account),
                       "client_name": "compare", "access": names, "user_role": "admin", "created_s": created,
                       "expires_s": expires, "signature": xxhash.XXH3_64bits(raw, len(raw))}, file)
        if function(port, "network-protocols", token.hex).get("status") != 412:
            return token.hex
    return None


def watch(process, port, where, seconds, functions):
    """Waits, and asks for the Functions in each of the last seconds."""
    tables = {name: [] for name in functions}
    token, start = None, time.monotonic()
    for second in range(1, seconds + 1):
        time.sleep(max(0, start + second - time.monotonic()))
        if process.poll() is not None:
            with open(f"{where}/out", encoding="utf-8", errors="replace") as out:
                sys.exit(f"the C daemon ended:\n{out.read()[-2000:]}")
        if functions and second + SNAPSHOTS > seconds:
            token = token or bearer_token(where, port)
            for name in functions:
                tables[name].append(function(port, name, token))
    return tables


def charts_of_c(port, path):
    charts = json.loads(get(port, "/api/v1/charts"))["charts"]
    configured = parse_configuration(get(port, "/netdata.conf"))
    # algorithms and factors are only in the database
    database = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
    rows = database.execute(
        "SELECT c.type || '.' || c.id, d.id, d.name, d.multiplier, d.divisor, d.algorithm, d.options"
        " FROM dimension d JOIN chart c USING (chart_id)").fetchall()
    database.close()
    dimensions = {}
    for chart, *dimension in rows:
        name, about = dimension[0], dimension[1:]
        dimensions.setdefault(chart, {})[name] = {
            "name": about[0], "multiplier": about[1], "divisor": about[2], "algorithm": ALGORITHMS[about[3]],
            "hidden": "hidden" in (about[4] or ""),
        }
    for name, chart in charts.items():
        chart["type"] = chart["chart_type"]
        chart["title"] = chart["title"].removesuffix(f" ({chart['name']})")
        chart["labels"] = {k: v for k, v in chart["chart_labels"].items() if not k.startswith("_collect_")}
        chart["variables"] = chart["chart_variables"]
        # in the order of the API, which leaves out the hidden ones
        shown, known = chart["dimensions"], dimensions.get(name, {})
        chart["dimensions"] = {id: known.get(id, "not in the database") for id in [*shown, *(known.keys() - shown)]}
    return charts, configured


def window_of(before, seconds, every):
    """The window that ends at `before`, on whole intervals of a chart."""
    before -= before % every
    return before - max(seconds // every, 1) * every, before


def stored_by_c(port, chart, after, before, every):
    """For each dimension, by its name, what C stored in the seconds after `after` up to `before`."""
    # with more points than the chart has, C would repeat them
    query = urllib.parse.urlencode({"chart": chart, "after": after, "before": before,
                                    "points": (before - after) // every,
                                    "group": "average", "format": "json", "options": "seconds|unaligned"})
    try:
        data = json.loads(get(port, f"/api/v1/data?{query}"))
    except urllib.error.HTTPError:
        return {}
    rows = [row for row in data["data"] if after < row[0] <= before]
    return {name: [row[at] for row in rows] for at, name in enumerate(data["labels"]) if at}


def compare(what, ours, theirs):
    """The differences, as lines."""
    return [f"{what} {key}: C has {theirs.get(key, 'nothing')!r}, this has {ours.get(key, 'nothing')!r}"
            for key in sorted({*ours, *theirs}) if ours.get(key) != theirs.get(key)]


def close(ours, theirs, tolerance):
    if isinstance(ours, (int, float)) and isinstance(theirs, (int, float)):
        return abs(ours - theirs) <= tolerance * max(abs(ours), abs(theirs))
    return ours == theirs


def series_difference(ours, theirs, tolerance):
    """Why two series of the same seconds do not agree, or None."""
    one = [value for value in ours if value is not None]
    other = [value for value in theirs if value is not None]
    if not one and not other:
        return None
    # one point more or less is where the window ends
    if not one or not other or abs(len(one) - len(other)) > 1:
        return f"C has {len(other)} points, this has {len(one)}"
    mean, mean_of_c = sum(one) / len(one), sum(other) / len(other)
    spread = max(one + other) - min(one + other)
    allowed = tolerance * max(abs(mean), abs(mean_of_c)) + spread / min(len(one), len(other))
    if abs(mean - mean_of_c) > allowed + 1e-6:
        return f"C has {mean_of_c:.7g} on average, this has {mean:.7g} (allowed {allowed:.3g})"
    return None


def agree(ours, theirs, tolerance):
    """Whether what two programs showed over some seconds can be the same."""
    one = [value for value in ours if value is not None]
    other = [value for value in theirs if value is not None]
    if not one or not other:
        return not one and not other or None in ours and None in theirs
    if all(isinstance(value, (int, float)) for value in one + other):
        apart = max(min(one) - max(other), min(other) - max(one), 0)
        return apart <= tolerance * max(map(abs, one + other)) + 1e-9
    return bool({json.dumps(value, sort_keys=True) for value in one}
                & {json.dumps(value, sort_keys=True) for value in other})


def table_differences(name, ours, theirs, tolerance):
    """The differences of the responses of a table over some seconds, the rows found by their first value; and how many
    rows C has at the end."""
    last, last_of_c = ours[-1], theirs[-1]
    lines = []
    for member in sorted({*last, *last_of_c} - {"data", "columns", "expires", "hostname"}):
        lines += compare(f"{name} member", {member: last.get(member)}, {member: last_of_c.get(member)})
    columns = [sorted(table.get("columns", {}), key=lambda c: table["columns"][c]["index"]) for table in (last, last_of_c)]
    if columns[0] != columns[1]:
        return lines + [f"{name}: C has the columns {columns[1]}, this {columns[0]}"], 0
    for column in columns[0]:
        one, other = last["columns"][column], last_of_c["columns"][column]
        for key in sorted({*one, *other}):
            if key == "max":
                seen = [[table.get("columns", {}).get(column, {}).get(key) for table in side] for side in (ours, theirs)]
                if not agree(*seen, tolerance):
                    lines.append(f"{name} column {column} {key}: C has {other.get(key)!r}, this has {one.get(key)!r}")
            elif one.get(key) != other.get(key):
                lines.append(f"{name} column {column} {key}: C has {other.get(key)!r}, this has {one.get(key)!r}")

    cells, keys = [{}, {}], [[], []]
    for side, (who, tables) in enumerate((("this", ours), ("C", theirs))):
        for table in tables:
            keys[side] = [row[0] if row else None for row in table.get("data", [])]
            for key in {key for key in keys[side] if keys[side].count(key) > 1}:
                lines.append(f"{name} row {key}: more than once in {who}")
            for row in table.get("data", []):
                if len(row) != len(columns[0]):
                    lines.append(f"{name} row {row[:1]}: {who} has {len(row)} values for {len(columns[0])} columns")
                for column, value in zip(columns[0], row):
                    cells[side].setdefault((row[0], column), []).append(value)
    for key in sorted({*keys[0], *keys[1]}, key=str):
        if key not in keys[0] or key not in keys[1]:
            lines.append(f"{name} row {key}: only in {'C' if key in keys[1] else 'this'}")
            continue
        for column in columns[0]:
            one, other = cells[0].get((key, column), []), cells[1].get((key, column), [])
            if not agree(one, other, tolerance):
                lines.append(f"{name} row {key} {column}: C has {other[-3:]!r}, this has {one[-3:]!r}")
    if keys[0] != keys[1] and sorted(keys[0], key=str) == sorted(keys[1], key=str):
        lines.append(f"{name}: C has the rows in the order {keys[1]}, this in {keys[0]}")
    # a fault that shows at each second is one difference
    return list(dict.fromkeys(lines)), len(keys[1])


def same_option(theirs, ours):
    """C writes durations with units, and `off` for none; `record` writes numbers."""
    if theirs == ours or (theirs == "off" and ours == "0"):
        return True
    duration = re.fullmatch(r"(\d+)(ms|s|m|h|d)", theirs)
    units = {"ms": 1, "s": 1, "m": 60, "h": 3600, "d": 86400}
    return bool(duration) and ours == str(int(duration[1]) * units[duration[2]])


def last_time(charts):
    """The time of the last point that `record` stored."""
    return max((d["points"][-1][0] for chart in charts.values() for d in chart["dimensions"] if d["points"]), default=0)


def differences(ours, theirs, options, configured, off, only, tolerance, stored):
    """`stored` gives what C stored of a chart. The answers are the lines, the charts of C that were compared, and those it
    has of other plugins."""
    lines, compared, nonzero = [], 0, 0
    wanted = lambda chart: (chart["module"] not in off and chart["plugin"] not in off
                            and (not only or chart["module"] in only))
    other_plugins = sorted({chart["plugin"] for chart in theirs.values() if chart["plugin"] not in PLUGINS})
    ours = {name: chart for name, chart in ours.items() if wanted(chart)}
    theirs = {name: chart for name, chart in theirs.items() if wanted(chart) and chart["plugin"] in PLUGINS}
    for name in sorted({*ours, *theirs}):
        if name not in ours or name not in theirs:
            chart = theirs.get(name) or ours[name]
            lines.append(f"{name}: only in {'C' if name in theirs else 'this'} ({chart['module']})")
            continue
        one, other = ours[name], theirs[name]
        one["name"] = re.sub(" +", "_", one["name"].translate(IN_NAMES))
        lines += compare(name, {f: one[f] for f in FIELDS}, {f: other[f] for f in FIELDS})
        lines += compare(f"{name} label", one["labels"], other["labels"])
        variables, variables_of_c = one["variables"], other["variables"]
        for key in sorted({*variables, *variables_of_c}):
            if not close(variables.get(key), variables_of_c.get(key), tolerance or 0):
                lines += compare(f"{name} variable", {key: variables.get(key)}, {key: variables_of_c.get(key)})
        one["dimensions"] = {dimension.pop("id"): dimension for dimension in one["dimensions"]}
        series = stored(name, one["update_every"]) if tolerance is not None else None
        for id, dimension in one["dimensions"].items():
            points = dimension.pop("points")
            if series is None or dimension["hidden"]:
                continue
            of_c = series[1].get(dimension["name"], series[1].get(id, []))
            after, before = series[0]
            here = [value for at, value in points if after < at <= before]
            compared += 1
            nonzero += any(of_c)
            if why := series_difference(here, of_c, tolerance):
                lines.append(f"{name} values of {id}: {why}")
        lines += compare(f"{name} dimension", one["dimensions"], other["dimensions"])
        order = [[id for id, about in dimensions.items() if about["hidden"] is False]
                 for dimensions in (one["dimensions"], other["dimensions"]) if "not in the database" not in
                 dimensions.values()]
        if len(order) == 2 and order[0] != order[1] and set(order[0]) == set(order[1]):
            lines.append(f"{name}: C has the dimensions in the order {order[1]}, this in {order[0]}")
    for section, name, value in options:
        if (section, name) not in configured:
            lines.append(f"option [{section}] {name}: only in this")
        elif not same_option(configured[section, name], value):
            lines.append(f"option [{section}] {name}: C has {configured[section, name]!r}, this has {value!r}")
    # the other modules of C are not here yet
    sections = {section for section, _, _ in options if section not in ("plugin:proc", "plugin:windows", "plugins")}
    known = {(section, name) for section, name, _ in options}
    lines += [f"option [{section}] {name}: only in C" for section, name in configured
              if section in sections and (section, name) not in known]
    if tolerance is not None:
        print(f"values of {compared} dimensions compared, {nonzero} of them not zero in C")
    return lines, theirs, other_plugins


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--netdata", help="the C daemon")
    parser.add_argument("--record", help="the example `record` of this crate")
    parser.add_argument("--recorded", help="what `record` printed already, in place of these two")
    parser.add_argument("--port", type=int, help="with --recorded: the port of the C daemon")
    parser.add_argument("--database", help="with --recorded: a copy of its netdata-meta.db")
    parser.add_argument("--seconds", type=int, default=90, help="virtual interfaces appear after 40")
    parser.add_argument("--window", type=int, default=30, help="the last seconds in which values are compared")
    parser.add_argument("--option", action="append", default=[], help="section|name|value, for both")
    parser.add_argument("--off", action="append", default=[], help="a module or plugin whose charts are not compared")
    parser.add_argument("--only", action="append", default=[], help="a module whose charts are compared, and no others")
    parser.add_argument("--values", type=float, metavar="TOLERANCE", help="compare the values too")
    parser.add_argument("--function", action="append", default=[], help="compare its responses")
    arguments = parser.parse_args()
    options = [option.split("|") for option in arguments.option]
    if any(len(option) != 3 for option in options):
        parser.error("an option is section|name|value")
    if arguments.values is not None and arguments.seconds < arguments.window + 15:
        parser.error("--seconds must be at least --window and 15 for the start")

    if arguments.recorded:
        if not arguments.port or not arguments.database or arguments.function or arguments.netdata or arguments.record:
            parser.error("--recorded needs --port and --database, and goes without --netdata, --record and --function")
        with open(arguments.recorded, encoding="utf-8") as file:
            recorded = json.load(file)
        theirs, configured = charts_of_c(arguments.port, arguments.database)
        report(arguments, recorded, theirs, configured, {}, arguments.port, last_time(recorded["charts"]) - 3)
        return
    if not arguments.netdata or not arguments.record:
        parser.error("--netdata and --record, or --recorded")

    # tc runs a helper of the daemon
    helpers = os.path.abspath(os.path.join(os.path.dirname(arguments.netdata), "../libexec/netdata/plugins.d"))
    environment = {"NETDATA_PLUGINS_DIR": helpers, **os.environ}
    of_record = [["plugins", name, "no"] for name in OFF] + options
    # it goes on for a while, so that it has all of the seconds that are compared
    command = [arguments.record, str(arguments.seconds + 5), *(part for option in of_record for part in option)]

    with (subprocess.Popen(command, stdout=subprocess.PIPE, env=environment) as record,
          daemon(arguments.netdata, options) as running):
        process, port, where = running
        tables = watch(process, port, where, arguments.seconds, arguments.function)
        theirs, configured = charts_of_c(port, f"{where}/cache/netdata-meta.db")
        before = int(time.time()) - 3
        recorded = json.loads(record.communicate()[0])
        report(arguments, recorded, theirs, configured, tables, port, before)


def report(arguments, recorded, theirs, configured, tables, port, before):
    """Compares and prints; the values up to the time `before`. The program ends with 1 when there are differences."""
    def stored(chart, every):
        window = window_of(before, arguments.window, every)
        return window, stored_by_c(port, chart, *window, every)

    lines, compared, others = differences(recorded["charts"], theirs, recorded["options"], configured,
                                          set(arguments.off), set(arguments.only), arguments.values, stored)
    for name in arguments.function:
        ours = recorded["functions"].get(name)
        if not ours:
            lines.append(f"{name}: `record` has no such Function")
            continue
        more, rows = table_differences(name, ours, tables[name], arguments.values or 0)
        lines += more
        print(f"{name}: {rows} rows of C compared over {len(tables[name])} answers")
    for line in lines:
        print(line)
    if others:
        print(f"not compared, as no collector makes them: the charts of {', '.join(others)}")
    dimensions = sum(len(chart["dimensions"]) for chart in compared.values())
    print(f"{len(compared)} charts and {dimensions} dimensions of C, {len(recorded['options'])} options,"
          f" {len(lines)} differences")
    for module in sorted({chart["module"] for chart in compared.values()}):
        print(f"  {module}: {sum(chart['module'] == module for chart in compared.values())} charts")
    sys.exit(bool(lines))


if __name__ == "__main__":
    main()
