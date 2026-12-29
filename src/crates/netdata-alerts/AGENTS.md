# Rules for the crate `netdata-alerts`

Follow the root [AGENTS.md](../../../AGENTS.md) and [src/crates/AGENTS.md](../AGENTS.md).

This crate runs the alert rules of `alerts.d` in the Agent. They are not the alerts of `health.d`, which
[netdata-health](../netdata-health) runs.

- What a rule means belongs into [alert-rules](../alert-rules), which MUST NOT know the Agent, a clock or files.
- `interface.rs` is the border to C; its C side is `src/health/alert-rules.c`. The build makes the C header from it: never
  write or edit the header. What the alerts of `health.d` need of C too, as the nodes, SQL and the configuration page, comes
  from `netdata-health`: do not add a second function for it.
- `store.rs` keeps the state in `alerts.db`, whose SQL is in [netdata-database](../netdata-database). A change of level MUST be stored before anybody is told; only when the disk does
  not work, people are told all the same. An Agent reads what an older one stored: a new field needs a default.
- `log.rs` is what `netdata-health` calls: it gets the alerts, their history and the rules, because it writes the answers of
  the API for both kinds of alerts, and passes on the requests of the configuration page. It is called under locks of the
  Agent, except `stop` and `configure`, and only `stop` may wait for a run.
- `schedule.rs` says when the rules run: after a sleep of the computer, or while all alerts are switched off, they do not, and
  that time does not count.
- `mail.rs` decides what people are told, and `post.rs` sends it with `alarm-notify.sh`, the script of the alerts of `health.d`.
  Users have their own copies of it: you MUST NOT change what its arguments mean.
- Only `entry.rs`, `interface.rs`, `readers.rs`, `log.rs`, `store.rs`, `cloud.rs` and `post.rs` need the Agent. Keep the
  rest testable with `cargo test`.
- `cloud.rs` keeps a copy of the alerts in the tables of the alerts of `health.d`, with `kind = 1`, for Netdata Cloud only. Cloud
  tells nobody of a REMOVED: an end is CLEAR first, and the row MUST stay until that was sent. Test a change with
  `tests/health-engine/test_alert_rules_cloud.py`, which has a model of Cloud.
- The chart that an alert is shown with is a part of its identity in Netdata Cloud. You MUST NOT change by accident what
  `place.rs` gives for an alert.
