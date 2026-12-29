#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Compares the charts of the collectors of this crate with those of the C daemon on this host.

With --values it also compares the collected values with those C stored last, and with --function the response of a
Function; numbers may differ by the given part of them.

It starts the C daemon with directories and a port of its own and stops it at the end, runs the example `record` with the
same options, and prints every difference of the modules that the example has. It ends with 1 when there are any.

    cargo build --example record -p nd-collect
    tools/compare_charts.py --netdata .../usr/sbin/netdata --record target/debug/examples/record \\
        --option 'plugin:proc:/proc/net/wireless|filename to monitor|/some/file'
"""

import argparse
import contextlib
import json
import os
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.request

ALGORITHMS = ["absolute", "incremental", "percentage-of-incremental-row", "percentage-of-absolute-row"]
OFF = ["tc", "idlejitter", "cgroups", "timex", "statsd", "profile", "enable running new plugins",
       "apps", "go.d", "netdata pulse"]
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


def get(port, path):
    with urllib.request.urlopen(f"http://127.0.0.1:{port}{path}", timeout=10) as answer:
        return answer.read().decode()


def charts_of_c(netdata, seconds, options, functions):
    with daemon(netdata, options) as (process, port, where):
        time.sleep(seconds)
        if process.poll() is not None:
            with open(f"{where}/out", encoding="utf-8", errors="replace") as out:
                sys.exit(f"the C daemon ended:\n{out.read()[-2000:]}")
        charts = json.loads(get(port, "/api/v1/charts"))["charts"]
        stored = json.loads(get(port, "/api/v1/allmetrics?format=json"))
        tables = {name: json.loads(get(port, f"/api/v1/function?function={name}")) for name in functions}
        configured = parse_configuration(get(port, "/netdata.conf"))
        # algorithms and factors are only in the database
        database = sqlite3.connect(f"file:{where}/cache/netdata-meta.db?mode=ro", uri=True)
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
        chart["stored"] = {id: d["value"] for id, d in stored.get(name, {}).get("dimensions", {}).items()}
    return charts, configured, tables


def compare(what, ours, theirs):
    """The differences, as lines."""
    return [f"{what} {key}: C has {theirs.get(key, 'nothing')!r}, this has {ours.get(key, 'nothing')!r}"
            for key in sorted({*ours, *theirs}) if ours.get(key) != theirs.get(key)]


def close(ours, theirs, tolerance):
    if isinstance(ours, (int, float)) and isinstance(theirs, (int, float)):
        return abs(ours - theirs) <= tolerance * max(abs(ours), abs(theirs))
    return ours == theirs


def table_differences(name, ours, theirs, tolerance):
    """The members of two table responses, the rows found by their first value."""
    lines = []
    for member in sorted({*ours, *theirs} - {"data", "columns", "expires", "hostname"}):
        lines += compare(f"{name} member", {member: ours.get(member)}, {member: theirs.get(member)})
    columns = [sorted(table.get("columns", {}), key=lambda c: table["columns"][c]["index"]) for table in (ours, theirs)]
    if columns[0] != columns[1]:
        return lines + [f"{name}: C has the columns {columns[1]}, this {columns[0]}"], 0
    for column in columns[0]:
        one, other = ours["columns"][column], theirs["columns"][column]
        for key in sorted({*one, *other}):
            if not close(one.get(key), other.get(key), tolerance):
                lines.append(f"{name} column {column} {key}: C has {other.get(key)!r}, this has {one.get(key)!r}")
    rows = [{row[0]: row for row in table.get("data", [])} for table in (ours, theirs)]
    for key in sorted({*rows[0], *rows[1]}):
        if key not in rows[0] or key not in rows[1]:
            lines.append(f"{name} row {key}: only in {'C' if key in rows[1] else 'this'}")
            continue
        for column, one, other in zip(columns[0], rows[0][key], rows[1][key]):
            if not close(one, other, tolerance):
                lines.append(f"{name} row {key} {column}: C has {other!r}, this has {one!r}")
    order = [[row[0] for row in table.get("data", [])] for table in (ours, theirs)]
    if order[0] != order[1] and set(order[0]) == set(order[1]):
        lines.append(f"{name}: C has the rows in the order {order[1]}, this in {order[0]}")
    return lines, len(rows[1])


def differences(ours, theirs, options, configured, tolerance):
    lines, nonzero = [], 0
    modules = {chart["module"] for chart in ours.values()}
    theirs = {name: chart for name, chart in theirs.items() if chart["module"] in modules}
    for name in sorted({*ours, *theirs}):
        if name not in ours or name not in theirs:
            lines.append(f"{name}: only in {'C' if name in theirs else 'this'}")
            continue
        one, other = ours[name], theirs[name]
        lines += compare(name, {f: one[f] for f in FIELDS}, {f: other[f] for f in FIELDS})
        lines += compare(f"{name} label", one["labels"], other["labels"])
        lines += compare(f"{name} variable", one["variables"], other["variables"])
        one["dimensions"] = {dimension.pop("id"): dimension for dimension in one["dimensions"]}
        for id, dimension in one["dimensions"].items():
            # the values change, unless the host is made for the comparison
            value = dimension.pop("value")
            if value is not None:
                value = value * dimension["multiplier"] / dimension["divisor"]
            stored = other["stored"].get(dimension["name"], other["stored"].get(id))
            if tolerance is not None and not dimension["hidden"] and not close(value, stored, tolerance):
                lines.append(f"{name} value of {id}: C has {stored!r}, this has {value!r}")
            elif tolerance is not None and stored:
                nonzero += 1
        lines += compare(f"{name} dimension", one["dimensions"], other["dimensions"])
        order = [[id for id, about in dimensions.items() if about["hidden"] is False]
                 for dimensions in (one["dimensions"], other["dimensions"]) if "not in the database" not in
                 dimensions.values()]
        if len(order) == 2 and order[0] != order[1] and set(order[0]) == set(order[1]):
            lines.append(f"{name}: C has the dimensions in the order {order[1]}, this in {order[0]}")
    for section, name, value in options:
        if (section, name) not in configured:
            lines.append(f"option [{section}] {name}: only in this")
        elif configured[section, name] != value:
            lines.append(f"option [{section}] {name}: C has {configured[section, name]!r}, this has {value!r}")
    # the other modules of C are not here yet
    sections = {section for section, _, _ in options if section not in ("plugin:proc", "plugins")}
    known = {(section, name) for section, name, _ in options}
    lines += [f"option [{section}] {name}: only in C" for section, name in configured
              if section in sections - {"plugins"} and (section, name) not in known]
    if tolerance is not None:
        print(f"{nonzero} values that are not zero are the same")
    return lines, theirs


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--netdata", required=True, help="the C daemon")
    parser.add_argument("--record", required=True, help="the example `record` of this crate")
    parser.add_argument("--seconds", type=int, default=50, help="virtual interfaces appear after 40")
    parser.add_argument("--option", action="append", default=[], help="section|name|value, for both")
    parser.add_argument("--values", type=float, metavar="TOLERANCE", help="compare the values too")
    parser.add_argument("--function", action="append", default=[], help="compare its response")
    arguments = parser.parse_args()
    options = [option.split("|") for option in arguments.option]
    if any(len(option) != 3 for option in options):
        parser.error("an option is section|name|value")

    command = [arguments.record, str(arguments.seconds), *(part for option in options for part in option)]
    with subprocess.Popen(command, stdout=subprocess.PIPE) as record:
        theirs, configured, tables = charts_of_c(arguments.netdata, arguments.seconds, options, arguments.function)
        recorded = json.loads(record.communicate()[0])
    lines, compared = differences(recorded["charts"], theirs, recorded["options"], configured, arguments.values)
    for name in arguments.function:
        more, rows = table_differences(name, recorded["functions"][name], tables[name], arguments.values or 0)
        lines += more
        print(f"{name}: {rows} rows of C compared")
    for line in lines:
        print(line)
    dimensions = sum(len(chart["dimensions"]) for chart in compared.values())
    print(f"{len(compared)} charts and {dimensions} dimensions of C, {len(recorded['options'])} options,"
          f" {len(lines)} differences")
    for module in sorted({chart["module"] for chart in compared.values()}):
        print(f"  {module}: {sum(chart['module'] == module for chart in compared.values())} charts")
    sys.exit(bool(lines))


if __name__ == "__main__":
    main()
