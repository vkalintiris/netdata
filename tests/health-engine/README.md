# Tests of the health engine

They play scenarios on the engine that runs in the Agent and check what they decided. No daemon, no waiting: a test clock
moves the time, so ten minutes of samples take milliseconds.

```
python3 -m pytest tests/health-engine --agent <netdata>
```

`<netdata>` is a binary built with `CMAKE_BUILD_TYPE=Debug` and `ENABLE_UNITTESTS` (the default). `-DNETDATA_INTERNAL_CHECKS=1` in `CFLAGS` finds more. Other
builds do not contain the player. Without `--agent` the tests are skipped.

- `test_scenarios.py` compares the trace of each directory in `scenarios/` with the stored `trace.jsonl`.
  If there is a `before.jsonl`, it is played first, and `scenario.jsonl` is the run after a restart. If a change of
  behavior is intended, run it with `--update` and review the difference.
- `test_behaviors.py` shows, one by one, what the engine does where a user might expect something else.
- `test_stock_statuses.py` drives every stock alert through every status that it can have, with charts and values that
  `drive.py` makes from the text of the alerts. It takes minutes; run it with `-n 6` of pytest-xdist.
- `test_rust.py` compares the Rust engine (`src/crates/health-engine`) with the C engine on random input: expressions,
  alert files, and whole runs of the engine (`random_engine.py`). `--count` sets how many inputs, `--seed` gives others.
  Without a `--reference` it still compares 400 runs with what the C engine gave then: `random_engine.txt` has the digests.
- `test_reference_readers.py` does the same for everybody else who reads or changes alerts: random runs with requests to the
  API, edits on the configuration page and messages to Netdata Cloud between their steps.
- `test_readers.py` compares what everybody who reads the alerts gets, as the text that it is, so the order counts: all versions of the API, queries with
  the alerts of their charts, nodes, badges, the shell variables, the functions about streaming. In fixed cases charts, nodes, labels, names and files change;
  `outside/readers_*.txt` has the answers. Random runs need a `--reference`. Two more tests ask while alerts come and go, and look at the memory.
- `test_answers.py` does the same with the answers that come from the databases, the history of alerts, the definitions and the log of a node, and with the
  tools of the MCP server. Many rows there are made with SQL, since no alert leads to them. `outside/answers_*.txt` has the answers, and of the largest
  ones only a digest. Random questions about random rows need a `--reference`.
- `test_outside.py` is about what others get from the alerts of `health.d`: arguments of scripts, tables, answers of the API, messages to Netdata Cloud.
  `outside/` has what an Agent with the C engine gave.
- `test_configuration.py` is about where the alerts of `health.d` come from: files of the user and of the stock, damaged requests of
  the configuration page, and files that an older Agent saved for that page. Fixed cases are compared with `outside/`, random ones
  with the `--reference`. `outside/damaged.txt` and `left_by_older.txt` have the messages and a digest for each case; run it with
  a `--reference` to see what is different.
- `test_silencers.py` is about what users silence with `/api/v1/manage/health`: the answers, the file that keeps it, and files that
  people wrote or damaged.
- `test_log.py` is about the log of the alerts of `health.d` in memory and in the tables, with the real metadata thread: rows that arise when a
  chart or a node goes, a database that refuses writes, retention, and an Agent that is killed. It has the lines in the Agent's log about the alerts of
  both kinds, the definitions of rules, which are stored before the events, and `-W sqlite-alert-cleanup`.
- `test_cloud.py` is about Netdata Cloud when something goes wrong or seldom happens: messages of Cloud that are damaged, messages to it that are refused,
  that break off or that are too many, a crash between a message and its mark, odd values in the tables, a node that is archived, and threads.
  `outside/cloud_*.txt` has when each message came, what it was about, and a digest of its bytes; run it with a `--reference` to see what is different.
- `test_messages.py` is about the messages of both kinds of alerts, from the outside: each argument of the notification script for odd, long and
  missing texts and values, how scripts end, the time limit, which scripts run at the same time, and an Agent that ends meanwhile. Scripts that hang do
  so in real time (`real`). One test runs `alarm-notify.sh` with a custom sender that writes a file; nothing is sent.
  Tests with the mark `rules` need `alerts.d`: leave them out (`-m 'not rules'`) for an Agent without PromQL.
- `test_nodes.py` plays alerts on several nodes.
- `test_unit.py` runs the small tests that are inside the Agent: `-W rustagenttest`, `-W healthconfigtest`, `-W alertqueuetest`.
- `test_alert_rules.py` plays the rules of `alerts.d`: on which node and chart an alert is, files that change, what ends an
  alert. With `--alert-replay src/crates/target/debug/alert-replay` it also gives random rules and data to the engine of these
  rules alone, which has to decide the same. `cargo build -p netdata-alert-rules --features fixtures` in `src/crates` makes it.
- `test_alert_rules_api.py`, `test_alert_rules_config.py` and `test_alert_rules_cloud.py` do the same for the API, the
  configuration page of the dashboard and Netdata Cloud, of which `cloud.py` is a model.
- `test_stock_alerts.py` checks that stock alerts fire and clear on charts as their collectors send them.

## The C engine

The engine is written in Rust, and has to do what the one in C did. With `--reference <netdata>` every test plays its scenario
a second time, on the C engine of that binary, and both have to write the same trace, byte for byte. Some mistakes are only
noticed this way, so run it after a change of the engine. Tests with the mark `reference` do nothing without it.

The C engine is not in the source any more. A binary that has it is a test build, as above, of commit `3466588264` or of an
earlier one of the branch that brought the Rust engine, with the player of the present source for steps and records that came later.
It also needs what `a21f6b017b` and `db37f5bdf3` changed in `src/database` and `src/plugins.d`: since then a missed reading leaves a gap, and the stored
runs have these gaps. `engine = c` in the section `[health]` of `netdata.conf` selects it there.

A build without `ENABLE_PROMQL` does not have the alerts of `alerts.d`: there, leave out `test_alert_rules*.py`.

With `--health-check src/crates/target/debug/health-check` a test also gives the trace to the Rust engine
alone, without an Agent, and fails at the first pass where it does something else. That tells which pass went wrong and why. `cargo build -p netdata-health-engine --features fixtures` makes the
program. `cargo test -p netdata-health-engine` does the same with the stored traces, without an Agent.

## How it works

`netdata -c <netdata.conf> -W health-trace=DIR` (`src/crates/netdata-health/src/player.rs`) reads `DIR/scenario.jsonl` and the alerts in
`DIR/health.d`, runs the real loop of the health thread, and writes `DIR/trace.jsonl` (`trace.rs` beside it). If there is a directory `DIR/stock.d`, it has the stock alerts. Where the loop would sleep, the player
plays the scenario until the time of the next pass. Notifications run `/bin/true`, unless `netdata.conf` names a script.

## Scenario

One JSON object per line; lines that start with `#` are comments. The first line is `start`.

| `do` | Members |
|---|---|
| `start` | `at` (Unix time), `labels` (of the host), `history` (samples kept per dimension). `save`: keep the database of the run in `DIR/state.db`; `restart`: start with it, as after a restart of the Agent. `same_numbers`: the alerts of all nodes have the same numbers, as they can in a real Agent; the trace does not tell the nodes apart then. `pause`: the rules of `alerts.d` wait at the start, as in a real Agent. Their database, `DIR/cache/alerts.db`, stays from run to run `file`: the database is `cache/netdata-meta.db`, which programs can read meanwhile, and which stays when the Agent is killed; `restart` goes on with it. `metasync`: the metadata thread runs too, which writes the rows that arise outside of a pass. With `steps` it does so at the steps `metasync` alone, so each run is the same; with `free` when it wants |
| `node` | `node`: its name, `labels`. One more node, always online; its charts are `node:chart` in the other steps |
| `chart` | `id` (`type.name`), `context`, `family`, `units`, `module`, `every`, `labels`, `dims`: a list of `id`, `name`, `algo`, `mul`, `div`. A second one with the same `id` changes all but the dimensions. `node`: not the first one |
| `run` | `n` seconds, `set`: chart to dimension to value, or to a list of values that repeats. `null`: not collected. `real`: each second takes a second, and the monotonic clock goes on by itself, also while a script runs; until a `run` without it |
| `stop` | the Agent is told to end, `after_ms` of real time later; the steps go on until then |
| `variable` | `name`, `value`; `chart` for a chart variable, else it is a variable of `node` or of the first one |
| `labels` | `labels`: the new labels of `node` or of the first one |
| `label` | `chart`, `name`, `value`: adds a label as `tc.plugin` does, without a new look at the alerts of the chart |
| `obsolete` | `chart` |
| `free` | `chart`: it does not exist any more, as after the cleanup of obsolete charts |
| `free_when_told` | `alert`, `chart`: the chart is freed while the next message of this alert is sent |
| `connect` | `node`, `labels`: a child connects, for the first time or again, with what `etc/stream.conf` says about the API key `health-trace`. `takes_over`: it does so while its earlier connection ends. `refused`: 1 when the service thread is busy with the node, so it is not connected |
| `disconnect` | `node`: this child disconnects. Without it the first node does, and is there again at the next pass |
| `archive` | `node`: it keeps nothing but its history, as when it is offline for long |
| `load_nodes` | makes the children that the tables know, archived, as the Agent does at its start. Their stored charts are not loaded, and the Agent refuses a child until they are, so none of them can come back in that run |
| `timezone` | `node` or the first one: `name` and `short` name of its time zone, `offset` to UTC in seconds |
| `remove_node` | `node`: a child that is offline is removed, as by `netdatacli remove-stale-node` |
| `metasync` | the metadata thread writes what waits, cleans up what is due, and the scenario waits until that is done |
| `busy` | `on`: other work of the Agent makes health wait, until a second step with `false` |
| `database` | `refuses`: from now on the database refuses `writes`, or `growth` as on a full disk, or `nothing`. Or `sql`: runs it, for values that the Agent does not write, and for triggers; `in: "alerts.d"`: in the database of `alerts.d`. Or `watch`: from now on the trace has a record `statement` for each statement whose text has this |
| `log` | writes the log in memory and in the tables as it is now |
| `when_told` | `alert`, `steps`: they are played while the next message of this alert is sent, right before its script starts. No `run` among them |
| `when_changed` | `alert`, `questions` as for `ask`: they are asked the next time that this alert gets other rules from the configuration page, right before these are in use; for one of `alerts.d` the next time that it is switched on or off, as also when it is added, right before that is done. Each has to be answered with 200. `run`: then the rules of `alerts.d` have a run |
| `switch` | `alert`, `on`: switches an alert on or off as in the dashboard; a `reload` switches all on |
| `silence` | `query`: as for `/api/v1/manage/health` |
| `get` | `path`, `query`: asks the API; `payload`: a text, or bytes, to send with it; `rights`: who asks, `anonymous`, or `none` when the Agent wants a token from everybody and gets none; `gone`: the client does not wait for the answer; with a number n it goes at the nth look at it; `slow_ms`: how long each look at the clock takes, for limits of time |
| `tool` | `name`, `arguments`: calls a tool of the MCP server; `slow_ms` as for `get` |
| `ask` | `questions`, a list of `path` and `query`: four threads ask them again and again while the next steps are played, until a step without them. Nobody looks at the answers |
| `hold`, `let_go` | `chart`: somebody uses it, as a query does, so it stays in memory when it is freed, until `let_go`. One at a time |
| `memory` | writes how much memory the process has, for a comparison between two such steps |
| `cloud` | what Netdata Cloud does with all nodes, `what`: `know` them (`only_ids`: they have the ids that Cloud gave them, but nothing is sent for them yet, as after a start), `online` and `offline`, `stream` (asks for the alerts), `check` the sum of the versions, `configs` (asks for all configurations), `version` (writes the sum of the Agent). `versions`: the sums that Cloud has, by node, for `stream` and `check`; without them, those of the Agent. `snapshot`: asks for all alerts. `message`: `name` and `hex`, the bytes of any message of Cloud; the id `ff000000-0000-4000-8000-000000000000` in it stands for that of the first node. `state` writes what `aclk-state` says, `late` how many events are due for some seconds and still in one of the queues. `refuse`: after `after` messages the next `times` are refused, with `too_big` for ever. `offline` and `crash` with `after`: right after so many messages, before the Agent notes the last one. `hold`: the push does not come until the same step with `on`: 0. `busy`: somebody tries to remove the nodes until the same step with `on`: 0. `threads`: the push to Cloud and the rules of `alerts.d` run in threads of their own until the same step with `on`: 0 |
| `suspend` | `seconds` that the machine sleeps; a negative number sets the clock back |
| `crash` | the Agent ends at once and stores nothing more; for a second run in the same directory. With `save`, `DIR/state.db` is as SQLite has it then |
| `file` | `name`, `text`: writes an alert file, for the next `reload`, or without `text` deletes the file; `in`: its directory, `health.d` by default |
| `reload` | reads the alert files again |
| `reload_alerts` | reads only those of `alerts.d` again, as `netdatacli reload-alerts` |
| `end_queries` | the Agent ends: no query of PromQL begins any more, as the first thing that its end does |
| `online` | `node` or the first one: the Agent takes it as collected, or with `on`: 0 not, without a word to anybody |
| `unread` | `node` or the first one: what the database knows of it is not read yet, as after a start, until the same step with `on`: 0 |
| `expression` | `text`; `values`: name to number; `constants`: a list of name and number, put in place of the names first, one after the other, as for `$green`. No alert is involved |
| `promql` | `queries`; `every` seconds, 1 by default: from now on asks these PromQL queries after the samples of each such second, on the data that the alerts see. Replaces the last such step |

The run ends at the first pass that the steps do not reach. Samples after the last pass are in the trace as `data`.

## Trace

One JSON object per line, its kind in `r`. Alerts (`a`), charts (`c`) and transitions (`e`) are numbered as they appear.
Charts and alert states are written only when they change. The numbers of the alerts and transitions of a second node
start at 1,000,000. `node` is left out for the first one.

| `r` | What it is |
|---|---|
| `file`, `problem` | an alert file, before it is read: a byte B that is no UTF-8 is the character U+F700 + B; what is wrong in it, as in the log |
| `config`, `rejected` | a rule as read from the last file: the text that its hash is computed from, and what that text leaves out; a rule that is not used |
| `settings` | what netdata.conf says about health, and the silencers of the last run |
| `host`, `rules`, `rule`, `chart`, `setvar`, `silence` | the setup, in the order that the engine uses |
| `data` | a chart before a pass: times, and per dimension the stored value, the raw value, its time |
| `context` | the charts of a context, in the order in which they joined it |
| `changed` | a chart that the engine looks at again before it evaluates; `labels`: its alerts are made again |
| `freed`, `disconnected`, `switched` | these steps; the transitions that they cause come before |
| `reload` | the alert files are read again: `file` to `rule` follow, and the transitions of the alerts that go and come |
| `pass`, `sleep` | the engine runs; the time of its next run |
| `lookup` | the result of a database query |
| `var`, `eval` | what a name in an expression resolved to; the result of an expression, or its error |
| `begin`, `loaded` | the first pass that looks at the host; an entry of the log that a restart begins with |
| `entry` | a transition, or a repetition |
| `expression` | the step, and what C made of it: `at`, the place of an error, or the text as printed, the result and the log |
| `alert_rule` | an alert of `alerts.d` (`a`) has another level: `because` says why when it was not the value |
| `alert_rule_message` | the shell command that sends a message about such an alert |
| `alert_rule_problem` | what is wrong with a rule, as in the log |
| `reload_alerts` | the time, and what the step answers: all problems, one in a line |
| `get` | the time, the path and the query, the HTTP code, the type of the content, in how many seconds it expires and whether it may be cached, if the answer says so, other headers, the answer as text, and for a client that goes how often somebody looked at it, and the most nodes that were held meanwhile |
| `tool` | the time, the name and the arguments, the code of the MCP server, its error, and its answer as text |
| `memory` | the resident memory in bytes, after what is free was given back; how often the texts that are kept once are in use |
| `promql` | the time, the number of the query, and the answer as the API gives it |
| `cloud`, `cloud_node`, `cloud_version` | a message to Netdata Cloud, as bytes: `cloud.py` reads it, and is a model of what Cloud does with it; the id that a node has there; the sum of the versions |
| `cloud_refused`, `cloud_state`, `cloud_late`, `cloud_later` | a message that a step refused, with the error; the answer to `aclk-state`; the step `late`; a message of Cloud that waits until its node is there again |
| `last_notified`, `notify`, `message` | the status sent before; sent, or why not; what the notification said |
| `state`, `gone` | the members of an alert that this pass changed, as everybody else reads them, with the number of the last transition; the alert does not exist any more |
| `metasync`, `gone_node` | this step; a node that does not exist any more, since the metadata thread or a step removed it |
| `log`, `in_memory`, `log_ends` | the step `log`: the entries in memory, the newest first; then the rows of the tables as `saved` |
| `counts`, `alerts` | how many alerts of a node have each status; the names of the alerts of a chart |
| `saved` | the log in the database at the end of the run, which a restart starts from |
| `end` | the last record: a trace without it was cut off |
