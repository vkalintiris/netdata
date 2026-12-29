# SPDX-License-Identifier: GPL-3.0-or-later
"""What Netdata Cloud makes of the messages of an Agent, as its service for alerts does it (cloud-alarm-processor-service)."""

import re
import struct
from pathlib import Path

import scenario

SCHEMAS = Path(__file__).resolve().parents[2] / "src/aclk/aclk-schemas/proto/alarm/v1"
RAISED = ("WARNING", "CRITICAL")
LEVELS = ("UNKNOWN", "REMOVED", "NOT_A_NUMBER", "CLEAR", *RAISED)


def read_schemas():
    """Message -> number of the field -> (its name, its type, whether it is a list)."""
    messages = {}
    for name in ("stream.proto", "config.proto"):
        text = re.sub(r"//.*", "", (SCHEMAS / name).read_text())
        for kind, message, body in re.findall(r"^(message|enum) (\w+)\s*\{(.*?)^\}", text, re.S | re.M):
            if kind == "enum":
                messages[message] = {int(n): value.removeprefix("ALARM_STATUS_") for value, n in re.findall(r"(\w+) = (\d+);", body)}
            else:
                fields = re.findall(r"(repeated )?(\w+) (\w+) = (\d+)", body)
                messages[message] = {int(n): (field, type, bool(many)) for many, type, field, n in fields}
    return messages


MESSAGES = read_schemas()


def decode(message, data, errors="strict"):
    """A message of Protocol Buffers as a dictionary. A field that was not sent has its default. errors: for bytes that are no UTF-8, which Cloud does not take."""
    empty = {"string": "", "double": 0.0, "AlarmConfiguration": {}, "AlarmStatus": "NULL"}
    fields = MESSAGES[message]
    found = {name: [] if many else empty.get(type, 0) for name, type, many in fields.values()}
    at = 0

    def varint():
        nonlocal at
        value = shift = 0
        while True:
            byte = data[at]
            at += 1
            value |= (byte & 127) << shift
            shift += 7
            if byte < 128:
                return value

    while at < len(data):
        key = varint()
        name, type, many = fields[key >> 3]
        if key & 7 == 0:
            value = varint()
            value = MESSAGES[type][value] if type == "AlarmStatus" else value
        elif key & 7 == 1:
            value, = struct.unpack("<d", data[at:at + 8])
            at += 8
        else:
            assert key & 7 == 2, "a kind of field that these messages do not have"
            size = varint()
            value = data[at:at + size]
            at += size
            value = value.decode(errors=errors) if type == "string" else decode(type, value, errors)
        if many:
            found[name].append(value)
        else:
            found[name] = value
    return found


class Cloud:
    def __init__(self):
        self.alerts = {}      # (node, name, chart) -> the last entry
        self.told = []        # (time, key, status before, status, text) of each message to people
        self.configs = {}
        self.chunks = {}
        self.entries = []     # every entry that came alone
        self.snapshots = 0
        self.nodes = {}       # id -> name

    def play(self, trace):
        """Takes all messages of a run. Compares the sums of the versions when the Agent says its own."""
        for record in scenario.records(trace, "cloud", "cloud_node", "cloud_version"):
            self.play_one(record)
        return self

    def play_one(self, record):
        if record["r"] == "cloud_node":
            self.nodes[record["id"]] = record["node"]
        elif record["r"] == "cloud_version":
            assert record["version"] == self.version(record["id"]), f"the sums differ at {record['now']}: {self.states()}"
        else:
            message = decode(record["name"], bytes.fromhex(record["hex"]))
            getattr(self, record["name"])(message, record["now"])

    def AlarmLogEntry(self, entry, now):
        self.entries.append({**entry, "sent": now})
        self.take(entry, now)

    def AlarmSnapshot(self, part, now):
        parts = self.chunks.setdefault(part["snapshot_uuid"], {})
        parts[part["chunk"]] = part["alarms"]
        if len(parts) < part["chunks"]:
            return
        entries = [entry for alarms in parts.values() for entry in alarms]
        self.snapshots += 1
        for entry in entries:
            self.take(entry, now)
        there = {self.key(entry) for entry in entries}
        assert len(there) == len(entries), "two alerts of a snapshot are one for Cloud"
        for key in [key for key in self.alerts if key[0] == part["node_id"] and key not in there]:
            before = self.alerts.pop(key)["status"]
            if before in RAISED:
                self.told.append((now, key, before, "CLEAR", "not in the snapshot"))

    def ProvideAlarmConfiguration(self, message, now):
        self.configs[message["config_hash"]] = message["config"]

    @staticmethod
    def key(entry):
        return entry["node_id"], entry["name"], entry["chart"]

    def take(self, entry, now):
        for name in ("value", "old_value"):
            assert abs(entry[name]) < float("inf") and entry[name] == entry[name], "Cloud cannot write this number"
        assert len(entry["chart_context"]) <= 255 and entry["transition_id"] and entry["config_hash"]
        key, status = self.key(entry), entry["status"]
        assert status in LEVELS
        last = self.alerts.get(key)
        if last and entry["when"] < last["when"]:
            return
        before = last["status"] if last else "CLEAR"
        if status == "REMOVED":
            # not one of the same second
            if last and last["when"] < entry["when"]:
                del self.alerts[key]
            return
        self.alerts[key] = entry
        up, down = LEVELS.index(status) > LEVELS.index(before), LEVELS.index(status) < LEVELS.index(before)
        if up and status in RAISED or down and before in RAISED and status in ("CLEAR", *RAISED):
            self.told.append((now, key, before, status, entry["rendered_info"]))

    def version(self, node):
        return sum(entry["when"] for key, entry in self.alerts.items() if key[0] == node)

    def states(self):
        """(node, name, chart, status) of each alert."""
        return sorted((self.nodes.get(node, node), name, chart, entry["status"]) for (node, name, chart), entry in self.alerts.items())

    def steps_told(self):
        return [(name, chart, before, status) for _, (_, name, chart), before, status, _ in self.told]
