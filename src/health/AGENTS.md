# Rules for the alert engine

This directory is part of the Netdata repository. Follow the root [AGENTS.md](../../AGENTS.md).

There are two alert engines, and both give the same answers:

- In Rust, which every build uses: [health-engine](../crates/health-engine) is the engine without the Agent, and
  [netdata-health](../crates/netdata-health) joins it with the Agent. Its C side is `health-rust.c`.
- In C, only for tests, which compare the two (`engine = c`): the evaluation in `health_event_loop.c`,
  `health_variable.c`, `rrdcalc.c`, `health_prototypes.c` and `health_notifications.c`. `health_rust_is_used()` marks where the two part.

Everything else exists once, in C: reading alert files, DynCfg, the log and its database, the API, Netdata Cloud, and the start
of the notification script.

- A change of what alerts do MUST be made in both engines, in the same change. The tests play each scenario on both and
  compare the traces byte for byte.
- You MUST run [the tests of the engines](../../tests/health-engine/README.md) after a change of either engine or of what
  they read. If a change of behavior is intended, update the stored traces and review the difference.
- The identity of an alert is a hash over its definition, which its history and Netdata Cloud use. You MUST NOT change what
  goes into it, or how a number in it is written, by accident: `config` in a trace shows it.
- The locks and their order are in the comment at the top of
  [interface.rs](../crates/netdata-health/src/interface.rs). The build makes the C header from that file: never write or edit
  a header.
- `health-engine` MUST NOT know C or the Agent. What it needs from a node is in its trait `Node`.

The rules of `alerts.d` are another kind of alert, with the language and the meaning of the rules of Prometheus:
[alert-rules](../crates/alert-rules) is their engine, [netdata-alerts](../crates/netdata-alerts) joins it with the Agent, and
`alert-rules.c` is its C side. Only builds with PromQL have them, because their rules are PromQL queries. An alert of one
kind MUST NOT have the name of one of the other.
[alert-rules.md](alert-rules.md) is their guide for users: a change of what a rule can say or does MUST change it too.

For the text of alerts, use the skill [health-alert-authoring](../../.agents/skills/health-alert-authoring/SKILL.md).
