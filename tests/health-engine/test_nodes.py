# SPDX-License-Identifier: GPL-3.0-or-later
"""Alerts of several nodes in one Agent: each sees only its own node. The Rust engine alone has one node, so it does not replay these."""

import pytest

import scenario

ALERTS = """
template: usage
      on: context.disk
    calc: $used + $offset
   every: 1s
    warn: $this > 50
      to: sysadmin

template: databases
      on: context.disk
host labels: role=db
    calc: $context.other.used
   every: 1s
    warn: $this > 5
      to: sysadmin
"""


@pytest.fixture
def nodes(play):
    def go(*steps):
        charts = [{"do": "chart", "id": id, "context": id.replace("test", "context"), "dims": [{"id": "used"}]} for id in ("test.disk", "test.other")]
        values = {"test.disk": {"used": 5}, "test.other": {"used": 1}, "web:test.disk": {"used": 60}, "web:test.other": {"used": 2},
                  "db:test.disk": {"used": 40}, "db:test.other": {"used": 30}}
        run = {"do": "run", "n": 20, "set": values}
        return play([
            {"do": "start", "labels": {"role": "parent"}},
            {"do": "node", "node": "web", "labels": {"role": "web"}},
            {"do": "node", "node": "db", "labels": {"role": "db"}},
            *charts, *({**chart, "node": node} for node in ("web", "db") for chart in charts),
            *({"do": "variable", "name": "offset", "value": value, **node}
              for value, node in ((0, {}), (100, {"node": "web"}), (3, {"node": "db"}))),
            run, *(step for each in steps for step in (each, run)),
        ], {"a.conf": ALERTS}, replay=False)

    return go


def last(trace):
    """(node, alert) -> value and status at the end."""
    names, states = {}, {}
    for r in scenario.records(trace, "entry", "state", "gone"):
        if r["r"] == "entry" and "name" in r:
            names[r["a"]] = ("parent", "web", "db")[r["a"] // 1_000_000], r["name"]
        elif r["r"] == "state":
            states.setdefault(r["a"], {}).update(r)
        elif r["r"] == "gone":
            del states[r["a"]]
    return {names[a]: (state["value"], state["status"]) for a, state in states.items()}


def test_each_node_has_its_own_labels_charts_and_variables(nodes):
    trace = nodes()
    assert last(trace) == {
        ("parent", "usage"): (5, "CLEAR"), ("web", "usage"): (160, "WARNING"), ("db", "usage"): (43, "CLEAR"),
        ("db", "databases"): (30, "WARNING")}
    counts = {r.get("node"): (r["clear"], r["warning"]) for r in scenario.records(trace, "counts")}
    assert counts == {None: (1, 0), "web": (0, 1), "db": (1, 1)}


def test_new_labels_of_one_node(nodes):
    states = last(nodes({"do": "labels", "node": "web", "labels": {"role": "db"}}))
    assert states["web", "databases"] == (2, "CLEAR")
    assert ("parent", "databases") not in states


def test_silence_of_one_node(nodes):
    trace = nodes({"do": "silence", "query": "cmd=DISABLE&hosts=web"},
                  {"do": "variable", "name": "offset", "value": 200},
                  {"do": "variable", "node": "web", "name": "offset", "value": 0})
    states = last(trace)
    assert states["parent", "usage"] == (205, "WARNING")
    assert states["web", "usage"] == (160, "WARNING")  # not evaluated any more
    assert states["db", "usage"] == (43, "CLEAR")


def test_switch_works_on_all_nodes(nodes):
    assert set(last(nodes({"do": "switch", "alert": "usage", "on": 0}))) == {("db", "databases")}
