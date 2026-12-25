# SPDX-License-Identifier: GPL-3.0-or-later
"""Every stock alert is driven through every status that its conditions can give.

Some are shipped switched off: they ask for a label with the pattern '!*', which nothing matches, and wait for the user
to name something. Here they get a pattern that matches.

It shows that the traces of the stock alerts, which other engines are compared with, cover them. It does not show that
an alert fits its collector: the charts are made from the alerts (drive.py).
"""

import collections

import pytest

import drive
import scenario

SEEDS = 12
PHASES = 40

NEVER = "its condition is one that no value meets: it only gives its value to other alerts"
NO_MODEL = "it looks at the anomaly bit, and the Agent of the tests has no trained model"
PART_OF_ITSELF = "the average of 10 seconds is at most 6 times the average of the minute that contains them"

# alert: statuses that it cannot reach here, why
UNREACHED = {
    "ceph_nvmeof_gateway_cpu_10m": ({"WARNING"}, NEVER),
    "ceph_nvmeof_read_latency_1m": ({"WARNING"}, NEVER),
    "ceph_nvmeof_write_latency_1m": ({"WARNING"}, NEVER),
    "ceph_nvmeof_read_operations_1m": ({"WARNING"}, NEVER),
    "ceph_nvmeof_write_operations_1m": ({"WARNING"}, NEVER),
    "ceph_nvmeof_gateway_namespaces": ({"WARNING"}, NEVER),
    "ceph_osd_all_up": ({"WARNING"}, NEVER),
    "snmp_bgp_peer_transitions_anomaly": ({"WARNING", "CRITICAL"}, NO_MODEL),
    "snmp_bgp_peer_family_transitions_anomaly": ({"WARNING", "CRITICAL"}, NO_MODEL),
    "snmp_bgp_peer_updates_anomaly": ({"WARNING", "CRITICAL"}, NO_MODEL),
    "snmp_bgp_peer_family_updates_anomaly": ({"WARNING", "CRITICAL"}, NO_MODEL),
    "snmp_bgp_peer_family_prefixes_accepted_anomaly": ({"WARNING", "CRITICAL"}, NO_MODEL),
    "10s_received_packets_storm": ({"WARNING", "CRITICAL"}, PART_OF_ITSELF),
    "kubelet_10s_pleg_relist_latency_quantile_099": ({"WARNING", "CRITICAL"}, PART_OF_ITSELF),
}


def statuses(rule):
    assert rule.attaches(), rule.name
    if not rule.warn and not rule.crit:
        return {"UNDEFINED"}
    wanted = {"CLEAR"} | ({"WARNING"} if rule.warn else set()) | ({"CRITICAL"} if rule.crit else set())
    return wanted - UNREACHED.get(rule.name, (set(), ""))[0]


@pytest.mark.parametrize("file", sorted(p.name for p in scenario.STOCK_ALERTS.glob("*.conf")))
def test_every_status_is_reached(play, file):
    alerts = {name: text.replace("=!*", "=*") for name, text in scenario.stock(file).items()}
    trace = play([{"do": "start"}], alerts)
    assert not list(scenario.records(trace, "rejected"))
    rules = [drive.Rule(r["text"]) for r in scenario.records(trace, "config")]

    for host_labels, group in drive.groups(rules):
        missing = {rule.name: statuses(rule) for rule in group}
        for seed in range(SEEDS):
            trace = play(drive.scenario(group, host_labels, f"{file} {seed}", PHASES), alerts)
            reached = collections.defaultdict(set)
            for name, _, _, to, _ in scenario.transitions(trace):
                reached[name].add(to)
            trace.unlink()

            for rule in group:
                assert not reached[rule.name] & UNREACHED.get(rule.name, (set(), ""))[0], rule.name
            for name in missing:
                missing[name] -= reached[name]
            missing = {name: rest for name, rest in missing.items() if rest}
            if not missing:
                break
        assert not missing
