# SPDX-License-Identifier: GPL-3.0-or-later
"""Stock alerts that could never fire, because their lookup named dimensions that the chart does not have.

The charts here have the dimensions that the collectors send: proc_net_dev.c, the contexts.yaml of the DB2 module, and
the vpn_gateway.yaml profile of Azure Monitor.
"""

import pytest

import scenario


def chart(id, context, dims, every=1, **labels):
    return {"do": "chart", "id": id, "context": context, "every": every, "labels": labels, "dims": dims}


def wifi(inbound, outbound):
    return {"net.wlan0": {"received": 100, "sent": 100}, "net_drops.wlan0": {"inbound": inbound, "outbound": outbound}}


WIFI = [chart("net.wlan0", "net.packets", [{"id": "received"}, {"id": "sent", "mul": -1}], device="wlan0"),
        chart("net_drops.wlan0", "net.drops", [{"id": "inbound"}, {"id": "outbound", "mul": -1}], device="wlan0")]
DB2 = [chart("db2.pool", "db2.bufferpool_hit_ratio",
             [{"id": "hits", "div": 1000}, {"id": "misses", "div": 1000}], every=10, bufferpool="pool")]
DIRECTIONS = [{"id": "egress"}, {"id": "ingress"}]
VPN = [chart("vpn.drops", "azure_monitor.vpn_gateway.tunnel_packet_drops", DIRECTIONS, every=60, resource_name="vpn"),
       chart("vpn.mismatch", "azure_monitor.vpn_gateway.tunnel_ts_mismatch_drops", DIRECTIONS, every=60, resource_name="vpn")]

# alert, file, charts, seconds of its window, values while healthy, values while broken, status when broken
CASES = [
    ("wifi_inbound_packets_dropped_ratio", "net.conf", WIFI, 600, wifi(1, 50), wifi(20, 0), "WARNING"),
    ("wifi_outbound_packets_dropped_ratio", "net.conf", WIFI, 600, wifi(50, 1), wifi(0, 20), "WARNING"),
    ("db2_bufferpool_hit_ratio_low", "db2.conf", DB2, 300,
     {"db2.pool": {"hits": 99000, "misses": 1000}}, {"db2.pool": {"hits": 75000, "misses": 25000}}, "WARNING"),
    # each direction alone is below the threshold of 50: the alert is on their sum
    ("am_vpn_gateway_tunnel_packet_drops", "azure_monitor_vpn_gateway.conf", VPN, 300,
     {"vpn.drops": {"egress": 2, "ingress": 2}}, {"vpn.drops": {"egress": 40, "ingress": 40}}, "WARNING"),
    ("am_vpn_gateway_tunnel_ts_mismatch_drops", "azure_monitor_vpn_gateway.conf", VPN, 300,
     {"vpn.mismatch": {"egress": 0, "ingress": 0}}, {"vpn.mismatch": {"egress": 8, "ingress": 8}}, "WARNING"),
]


@pytest.mark.parametrize("name, file, charts, window, healthy, broken, status", CASES, ids=[c[0] for c in CASES])
def test_fires_and_clears(play, name, file, charts, window, healthy, broken, status):
    steps = [{"do": "start", "labels": {"_os": "linux"}}, *charts,
             {"do": "run", "n": 2 * window, "set": healthy},
             {"do": "run", "n": 2 * window, "set": broken},
             {"do": "run", "n": 2 * window, "set": healthy}]
    trace = play(steps, scenario.stock(file))

    seen = [to for alert, _, _, to, _ in scenario.transitions(trace) if alert == name and to != "REMOVED"]
    while seen and seen[0] == "UNINITIALIZED":
        seen.pop(0)
    assert seen == ["CLEAR", status, "CLEAR"]
