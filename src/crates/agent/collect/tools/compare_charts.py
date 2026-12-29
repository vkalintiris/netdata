#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Compares the charts of the collectors of this crate with those of the C daemon on this host.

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
OFF = ["tc", "idlejitter", "cgroups", "diskspace", "timex", "statsd", "profile", "enable running new plugins",
       "apps", "go.d", "netdata pulse"]
FIELDS = ["name", "context", "family", "title", "units", "plugin", "module", "priority", "type", "update_every"]


def configuration(where, port, options):
    sections = {
        "directories": {name: f"{where}/{name}" for name in ("config", "cache", "lib", "log", "web")},
        "db": {"db": "ram", "retention": "600"},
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


def charts_of_c(netdata, seconds, options):
    with daemon(netdata, options) as (process, port, where):
        time.sleep(seconds)
        if process.poll() is not None:
            with open(f"{where}/out", encoding="utf-8", errors="replace") as out:
                sys.exit(f"the C daemon ended:\n{out.read()[-2000:]}")
        charts = json.loads(get(port, "/api/v1/charts"))["charts"]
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
    return charts, configured


def compare(what, ours, theirs):
    """The differences, as lines."""
    return [f"{what} {key}: C has {theirs.get(key, 'nothing')!r}, this has {ours.get(key, 'nothing')!r}"
            for key in sorted({*ours, *theirs}) if ours.get(key) != theirs.get(key)]


def differences(ours, theirs, options, configured):
    lines = []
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
        # the values change
        one["dimensions"] = {dimension.pop("id"): dimension for dimension in one["dimensions"]}
        for dimension in one["dimensions"].values():
            del dimension["value"]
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
    sections = {section for section, _, _ in options if section != "plugin:proc"}
    known = {(section, name) for section, name, _ in options}
    lines += [f"option [{section}] {name}: only in C" for section, name in configured
              if section in sections and (section, name) not in known]
    return lines, theirs


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--netdata", required=True, help="the C daemon")
    parser.add_argument("--record", required=True, help="the example `record` of this crate")
    parser.add_argument("--seconds", type=int, default=50, help="virtual interfaces appear after 40")
    parser.add_argument("--option", action="append", default=[], help="section|name|value, for both")
    arguments = parser.parse_args()
    options = [option.split("|") for option in arguments.option]
    if any(len(option) != 3 for option in options):
        parser.error("an option is section|name|value")

    command = [arguments.record, str(arguments.seconds), *(part for option in options for part in option)]
    with subprocess.Popen(command, stdout=subprocess.PIPE) as record:
        theirs, configured = charts_of_c(arguments.netdata, arguments.seconds, options)
        recorded = json.loads(record.communicate()[0])
    lines, compared = differences(recorded["charts"], theirs, recorded["options"], configured)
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
