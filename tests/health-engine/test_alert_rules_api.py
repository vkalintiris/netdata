# SPDX-License-Identifier: GPL-3.0-or-later
"""The API shows the alerts of alerts.d as it shows those of health.d, because the dashboard and Netdata Cloud read nothing else."""

import json

import scenario
from test_alert_rules import BEGIN, USAGE, chart, database, messages, rules, run  # noqa: F401  rules is a fixture

WHOLE = "options=summary,values,instances,minify"
OLD = {"old.conf": "template: old_usage\n on: context.disk\n calc: $used\n every: 10s\n warn: $this > 80\n info: from health.d\n"}


def get(path, query=""):
    return {"do": "get", "path": path, "query": query}


def answers(trace):
    """What each request got: the object, or the code when that is not 200."""
    return [json.loads(r["answer"]) if r["code"] == 200 else r["code"] for r in scenario.records(trace, "get")]


def by_name(answer):
    return sorted((one["nm"], one["ch"], one["st"]) for one in answer["alert_instances"])


def test_an_alert_beside_one_of_health_d(rules):
    trace = rules([chart("disk.root", "/"), chart("disk.data", "/data"), run(40, {"disk.root": 95, "disk.data": 10}),
                   get("/api/v3/alerts", WHOLE), get("/api/v3/alerts", WHOLE + "&status=raised"),
                   get("/api/v3/alerts", WHOLE + "&alert=disk_usage"), get("/api/v3/alerts", WHOLE + "&scope_contexts=other"),
                   get("/api/v3/nodes")], alerts=OLD)
    whole, raised, one, none, nodes = answers(trace)
    assert by_name(whole) == [("disk_usage", "disk.data", "CLEAR"), ("disk_usage", "disk.root", "CRITICAL"),
                              ("old_usage", "disk.data", "CLEAR"), ("old_usage", "disk.root", "WARNING")]
    assert by_name(raised) == [("disk_usage", "disk.root", "CRITICAL"), ("old_usage", "disk.root", "WARNING")]
    assert {name for name, _, _ in by_name(one)} == {"disk_usage"} and none["alert_instances"] == []
    summary, = one["alerts"]
    assert (summary["cr"], summary["wr"], summary["cl"], summary["in"], summary["nd"], summary["cfg"]) == (1, 0, 1, 2, 1, 1)
    assert summary["sum"] == "Disk {{ $labels.mount_point }} is {{ $value }}% full"
    root, = [i for i in one["alert_instances"] if i["ch"] == "disk.root"]
    assert (root["v"], root["t"], root["tr_v"], root["tr_t"]) == (95, BEGIN + 40, 95, BEGIN + 10)
    assert (root["ctx"], root["units"], root["to"], root["cl"], root["sum"]) == ("context.disk", "%", "sysadmin", "Other", "Disk / is 95% full")
    health = nodes["nodes"][0]["health"]["alerts"]
    assert (health["critical"], health["warning"], health["clear"]) == (1, 1, 2)


def test_only_the_new_alert_of_a_node_is_raised(rules):
    """The node of the old alerts has none that is raised, and the other one has no old alert at all."""
    calm = {"calm.conf": "alarm: calm\n on: disk.root\n calc: $used\n every: 10s\n warn: $this > 100\n"}
    trace = rules([{"do": "node", "node": "web"}, chart("disk.root", "/"), chart("disk.web", "/", node="web"),
                   run(40, {"disk.root": 95, "web:disk.web": 85}), get("/api/v3/alerts", WHOLE + "&status=raised"),
                   get("/api/v3/alerts", WHOLE + "&nodes=web"), get("/api/v3/alerts", "options=summary,minify&status=warning")], alerts=calm)
    raised, web, warning = answers(trace)
    assert by_name(raised) == [("disk_usage", "disk.root", "CRITICAL"), ("disk_usage", "disk.web", "WARNING")]
    names = {node["ni"]: node["nm"] for node in raised["nodes"]}
    assert {one["ch"]: names[one["ni"]] for one in raised["alert_instances"]} == {"disk.root": "unittest", "disk.web": "web"}
    assert by_name(web) == [("disk_usage", "disk.web", "WARNING")]
    assert [a["wr"] for a in warning["alerts"]] == [1] and "web" in [n["nm"] for n in warning["nodes"]]


def details(root, rules, text=USAGE):
    """Asks for the details of each alert as the dashboard does: the last transition, and what the rule said then."""
    calls = [query for transition, config in database(root, "SELECT t.uuid, t.definition FROM transition t ORDER BY t.id") for query in
             (get("/api/v3/alert_transitions", "options=minify&transition=" + transition), get("/api/v3/alert_config", "config=" + config))]
    alerts, *found = answers(rules([chart("disk.root", "/"), run(1, {"disk.root": 50}), get("/api/v3/alerts", WHOLE), *calls],
                                   text, start={"at": BEGIN + 100, "pause": 60}, root=root))
    return alerts, found[::2], found[1::2]


def test_each_alert_leads_to_its_transition_and_rule(rules, tmp_path):
    rules([chart("disk.root", "/"), chart("disk.data", "/data"), run(40, {"disk.root": 10, "disk.data": 85}), run(30, {"disk.root": 95})],
          root=tmp_path)
    alerts, transitions, configs = details(tmp_path, rules)
    logged = {one["transition_id"]: one for answer in transitions for one in answer["transitions"]}
    known = {config["config_hash_id"]: config for config in configs}
    assert len(alerts["alert_instances"]) == 2
    for alert in alerts["alert_instances"]:
        last = logged[alert["tr_i"]]
        assert (last["alert"], last["instance"], last["new"]["status"], last["gi"]) == (alert["nm"], alert["ch"], alert["st"], alert["gi"])
        assert last["config_hash_id"] == alert["cfg"]
        config = known[alert["cfg"]]
        assert config["selectors"]["type"] == "template" and config["selectors"]["on"] == "context.disk"
        assert config["value"]["update_every"] == 10 and config["value"]["calc"].startswith("max by (netdata_host_id")
        assert (config["status"]["warn"], config["status"]["crit"]) == ("above: 80, clear: 70", "above: 90, clear: 80")
        assert config["notification"]["to"] == "sysadmin"


def test_events(rules):
    """Both kinds in one list, the newest first, without those that only say that an alert is there."""
    trace = rules([chart("disk.root", "/"), run(30, {"disk.root": 10}), run(30, {"disk.root": 85}), run(30, {"disk.root": 10}),
                   get("/api/v3/alert_transitions", "options=minify&after=-600&last=100"), get("/api/v3/alert_transitions", "options=minify&after=-600&last=2"),
                   get("/api/v3/alert_transitions", "options=minify&after=-600&last=100&f_alert=disk_usage&f_status=WARNING"),
                   get("/api/v3/alert_transitions", "options=minify,config&after=-600&last=100"),
                   get("/api/v3/alert_transitions", "options=minify&after=-600&last=100&nodes=another")], alerts=OLD)
    whole, last, some, configs, none = answers(trace)
    seen = [(one["alert"], one["old"]["status"], one["new"]["status"]) for one in whole["transitions"]]
    assert sorted(seen) == [("disk_usage", "CLEAR", "WARNING"), ("disk_usage", "WARNING", "CLEAR"),
                            ("old_usage", "CLEAR", "WARNING"), ("old_usage", "WARNING", "CLEAR")]
    assert whole["items"]["matched"] == whole["items"]["returned"] == 4 and last["items"]["after"] == 2
    order = [one["gi"] for one in whole["transitions"]]
    assert order == sorted(order, reverse=True) and [one["gi"] for one in last["transitions"]] == order[:2]
    one, = some["transitions"]
    assert (one["old"]["value"], one["new"]["value"], one["old"]["duration"], one["units"]) == (10, 85, 30, "%")
    assert {facet["id"]: facet["options"] for facet in whole["facets"]}["f_alert"] != []
    assert {(config["name"], config["selectors"]["on"]) for config in configs["configurations"]} == {
        ("disk_usage", "context.disk"), ("old_usage", "context.disk")}
    assert none["transitions"] == []


def test_missing_data(rules):
    """The dashboard shows null as 0, so a value that is not there is left out, and the text says since when."""
    text = USAGE.replace('unit: "%"', 'unit: "%"\n        no_data: {critical: 1m}').replace("summary:", "description: Look.\n          summary:")
    trace = rules([chart("disk.root", "/"), run(30, {"disk.root": 50}), {"do": "run", "n": 110, "set": {"disk.root": {"used": None}}},
                   get("/api/v3/alerts", WHOLE), get("/api/v3/alert_transitions", "options=minify&after=-600&last=1")], text)
    alerts, events = answers(trace)
    alert, = alerts["alert_instances"]
    assert alert["st"] == "CRITICAL" and "v" not in alert and alert["t"] <= BEGIN + 90
    assert alert["info"].startswith("No data since 2023-11-14 22:1") and alert["info"].endswith(" UTC, last value 50%. Look.")
    event, = events["transitions"]
    assert "value" not in event["new"] and event["old"]["value"] == 50
    assert event["info"] == "The status changed, because its data is missing. Look."


def test_ordinary_rule(rules):
    """It has an alert only while it is raised."""
    text = """groups: [{name: g, interval: 10s, rules: [
        {alert: Full, expr: 'context_disk > 80', for: 20s, labels: {severity: critical, class: Utilization, type: System, component: Disk}},
        {alert: Html, expr: 'context_disk <context_disk'}]}]"""
    trace = rules([chart("disk.root", "/"), run(10, {"disk.root": 90}), get("/api/v3/alerts", WHOLE), run(30, {"disk.root": 90}),
                   get("/api/v3/alerts", WHOLE), run(20, {"disk.root": 10}), get("/api/v3/alerts", WHOLE),
                   get("/api/v3/alert_transitions", "options=minify,config&after=-600&last=1")], text)
    pending, raised, ended, events = answers(trace)
    assert pending["alert_instances"] == [] == ended["alert_instances"]
    alert, = raised["alert_instances"]
    assert (alert["nm"], alert["st"], alert["cl"], alert["tp"], alert["cm"]) == ("Full", "CRITICAL", "Utilization", "System", "Disk")
    config, = events["configurations"]
    assert config["status"] == {"crit": "the query has a result, for: 20s"}


def test_what_is_not_there(rules):
    nothing = "00000000-0000-0000-0000-000000000001"
    trace = rules([chart("disk.root", "/"), run(1, {"disk.root": 10}), get("/api/v3/alert_config", "config=" + nothing),
                   get("/api/v3/alert_transitions", "options=minify&transition=" + nothing), get("/api/v3/alerts", WHOLE + "&transition=" + nothing)],
                  "groups: []")
    config, transitions, alerts = answers(trace)
    assert config == 404 == alerts and transitions["transitions"] == []


def test_versions_change_with_the_alerts(rules):
    steps = [chart("disk.root", "/"), run(20, {"disk.root": 10}), get("/api/v3/versions"), run(20, {"disk.root": 10}), get("/api/v3/versions"),
             run(20, {"disk.root": 95}), get("/api/v3/versions"), chart("disk.data", "/data"), run(20, {"disk.data": 10}), get("/api/v3/versions"),
             {"do": "file", "in": "alerts.d", "name": "a.yaml", "text": USAGE.replace("clear: 70", "clear: 60")}, {"do": "reload"},
             run(20, {"disk.root": 95}), get("/api/v3/versions")]
    first, same, raised, more, edited = [(a["versions"]["alerts_hard_hash"], a["versions"]["alerts_soft_hash"]) for a in answers(rules(steps))]
    assert first == same and first[0] == raised[0] and first[1] != raised[1] and more[0] != raised[0]
    assert edited[0] != more[0] and edited[1] == more[1]


def test_rules_and_alerts_of_prometheus(rules):
    """/api/v1/rules and /api/v1/alerts have the fields of Prometheus, for Grafana; those that it does not have are added."""
    text = """groups:
  - name: plain
    interval: 10s
    limit: 5
    rules:
      - {alert: Full, expr: 'context_disk > 80', for: 20s, keep_firing_for: 1m, labels: {severity: critical, team: "a{{ $value }}"}, annotations: {summary: s}}
      - {alert: Never, expr: 'context_disk > 1000'}
      - {record: r, expr: context_disk}
  - name: levels
    rules:
      - {alert: usage, every: 10s, unit: "%", expr: 'max by (netdata_host_id, mount_point) (context_disk)', warning: {above: 80, clear: 70}, no_data: {critical: 1m}}
      - {alert: old_usage, expr: context_disk, warning: {above: 1}}
      - {alert: broken, every: 10s, expr: 'context_disk * on () group_left () (context_disk)'}
"""
    asked = ["/api/v1/rules", "/api/v1/alerts"]
    trace = rules([{"do": "node", "node": "web"}, chart("disk.root", "/"), chart("disk.web", "/", node="web"), get(asked[0]),
                   run(10, {"disk.root": 90, "web:disk.web": 85}), *map(get, asked),
                   run(30, {"disk.root": 90, "web:disk.web": 85}), *map(get, asked), get("/host/web/api/v1/alerts"), get("/host/web/api/v1/rules"),
                   get(asked[0], "rule_name[]=usage&rule_name%5B%5D=Never&exclude_alerts=true"), get(asked[0], "type=record"), get(asked[0], "rule_group[]=no"),
                   get(asked[0], "type=x"),
                   run(20, {"disk.root": 50, "web:disk.web": 50}), get(asked[1])], text, alerts=OLD)
    assert {(r["type"], r.get("no_cache")) for r in scenario.records(trace, "get")} == {("application/json", 1)}
    records = list(scenario.records(trace, "get"))
    assert [r["code"] for r in records] == [200] * 10 + [400, 200]
    first, early, pending, whole, raised, of_web, rules_of_web, some, recordings, none, wrong, ended = [json.loads(r["answer"]) for r in records]
    assert [rule["state"] for group in first["data"]["groups"] for rule in group["rules"]] == ["unknown"] * 5

    assert {(a["labels"]["alertname"], a["state"]) for a in pending["data"]["alerts"]} == {("Full", "pending"), ("usage", "firing")}
    assert all("level" not in a and "transitionId" not in a for a in pending["data"]["alerts"] if a["state"] == "pending")
    assert [rule["state"] for rule in early["data"]["groups"][0]["rules"]] == ["pending", "inactive"]

    plain, levels = whole["data"]["groups"]
    assert (plain["name"], plain["interval"], plain["limit"], plain["file"].endswith("/a.yaml")) == ("plain", 10, 5, True)
    assert plain["lastEvaluation"] == "2023-11-14T22:14:00Z"
    full = plain["rules"][0]
    assert (full["state"], full["health"], full["type"], full["duration"], full["keepFiringFor"]) == ("firing", "ok", "alerting", 20, 60)
    assert full["query"] == "context_disk > 80" and full["labels"] == {"severity": "critical", "team": "a{{ $value }}"} and "warning" not in full
    usage, old, broken = levels["rules"]
    assert (usage["warning"], usage["critical"], usage["unit"], usage["interval"]) == ("above: 80, clear: 70", "no_data: 1m", "%", 10)
    assert (old["health"], old["state"]) == ("err", "unknown") and "health.d has an alert with this name" in old["lastError"]
    assert broken["health"] == "err" and broken["lastError"] and broken["alerts"] == []

    alerts = {(a["labels"]["alertname"], a["labels"]["netdata_host_name"] if "netdata_host_name" in a["labels"] else a["value"]): a
              for a in raised["data"]["alerts"]}
    assert len(alerts) == 4 and {a["state"] for a in alerts.values()} == {"firing"}
    one = alerts["Full", "web"]
    assert (one["value"], one["level"], one["activeAt"], one["labels"]["team"]) == ("8.5e+01", "critical", "2023-11-14T22:13:30Z", "a85")
    assert {a["node"] for a in of_web["data"]["alerts"]} == {one["node"]} and len(of_web["data"]["alerts"]) == 2
    assert [len(rule["alerts"]) for group in rules_of_web["data"]["groups"] for rule in group["rules"]] == [1, 0, 1, 0, 0]

    assert [(rule["name"], rule["alerts"]) for group in some["data"]["groups"] for rule in group["rules"]] == [("Never", None), ("usage", None)]
    assert recordings["data"] == none["data"] == {"groups": []}
    assert wrong == {"status": "error", "errorType": "bad_data", "error": 'invalid parameter "type": not supported value "x"'}
    # the level alert is well, the ordinary one is held by keep_firing_for
    assert {(a["labels"]["alertname"], "keepFiringSince" in a) for a in ended["data"]["alerts"]} == {("Full", True)}


def test_without_a_summary(rules):
    """The dashboard makes one from the name, and the script gets the name."""
    trace = rules([chart("disk.root", "/"), run(30, {"disk.root": 90}), get("/api/v3/alerts", WHOLE)],
                  "groups: [{name: g, interval: 10s, rules: [{alert: whole_node, expr: context_disk, warning: {above: 1}}]}]")
    alert, = answers(trace)[0]["alert_instances"]
    assert not alert["sum"]
    message, = messages(trace)
    assert message["summary"] == "whole_node"
