# Rules for the alert engine

This directory is part of the Netdata repository. Follow the root [AGENTS.md](../../AGENTS.md).

Rust has:

- the engine, which decides what alerts exist, what status they have and what is sent;
- the configuration: alert files, the identity of a rule, and what people do on the configuration page, with both kinds of
  alerts ([page.rs](../crates/netdata-health/src/page.rs));
- the silencers, and the commands that change them;
- the log of the alerts, in memory and in the database, and what each rule said. Netdata Cloud gets an event, and the next start
  reads it, only with the definition of its rule: definitions MUST be stored first, unless the database refuses them;
- the lines about events in the Agent's log ([told.rs](../crates/netdata-health/src/told.rs)), of both kinds of alerts;
- the loop over all nodes, the settings of `netdata.conf`, and when a node has alerts;
- the messages: the command that runs the notification script, and the wait for its end;
- everything that tells Netdata Cloud about the alerts of both kinds: the messages
  ([cloud.rs](../crates/health-engine/src/cloud.rs)), the queues, and what Cloud asks for
  ([cloud.rs](../crates/netdata-health/src/cloud.rs));
- the answers of the API about alerts ([answers](../crates/health-engine/src/answers)): the lists, the history, and what a rule
  said, of both kinds of alerts, and those of version 1. For `/api/v3/alerts`, C goes through the nodes and their charts;
- the alerts as everybody else sees them. A reader in C takes a list with `netdata_health_alerts_of_chart()` or
  `netdata_health_alerts_of_host()`, or the numbers of `netdata_health_counts()`. An alert or its chart may be gone by then.

[health-engine](../crates/health-engine) is all of that without the Agent, and [netdata-health](../crates/netdata-health) joins
it with the Agent.

What is left in C reads or changes something that only C has. It decides nothing about alerts:

| File | What it needs of C |
|---|---|
| `health.c` | the settings of `netdata.conf`; the entry of the thread |
| `health-rust.c` | the flags of a chart that changed; `BUFFER` for who reads the alerts in C |
| `health-fields-rust.c` | what a host and a chart keep for the alerts: a pointer that only Rust uses, and the flags. For the crate `netdata-agent` |
| `alert-rules.c` | only in builds with PromQL: the entry of their thread, two answers of the API |
| `health-unittest.c` | only in builds with tests: starts those that need the Agent, which are in Rust (`agent_tests.rs` of [netdata-health](../crates/netdata-health)). The scenarios of `tests/health-engine` are played and traced there too (`player.rs`, `trace.rs`) |

A new function there needs a reason of this kind. What Rust calls is declared in the crate
[netdata-agent](../crates/netdata-agent/AGENTS.md), and nowhere else. What C calls is in `interface.rs` of the crate that has it.

- You MUST run [the tests of the engine](../../tests/health-engine/README.md) after a change of the engine or of what it reads.
  They hold it to what the engine in C did, which users' alerts rely on. If a change of behavior is intended, update the stored
  traces and digests, and review the difference.
- The identity of an alert is a hash over its definition, which its history and Netdata Cloud use. You MUST NOT change what
  goes into it, or how a number in it is written, by accident: `config` in a trace shows it.
- The locks and their order are in the comment at the top of
  [interface.rs](../crates/netdata-health/src/interface.rs). The build makes the C header from that file: never write or edit
  a header.
- `health-engine` MUST NOT know C or the Agent. What it needs from a node is in its trait `Node`.
- Users have their own notification scripts: you MUST NOT change the number, the order or the meaning of the arguments in
  [message.rs](../crates/health-engine/src/message.rs).

The rules of `alerts.d` are another kind of alert, with the language and the meaning of the rules of Prometheus:
[alert-rules](../crates/alert-rules) is their engine, [netdata-alerts](../crates/netdata-alerts) joins it with the Agent, and
`alert-rules.c` is what only they need of C. Only builds with PromQL have them, because
their rules are PromQL queries. An alert of one kind MUST NOT have the name of one of the other.
[alert-rules.md](alert-rules.md) is their guide for users: a change of what a rule can say or does MUST change it too.

For the text of alerts, use the skill [health-alert-authoring](../../.agents/skills/health-alert-authoring/SKILL.md).
