# How to change the agent

Read [ARCHITECTURE.md](ARCHITECTURE.md) first. Guides are in the code, with examples: a collector in
`collect-framework/src/lib.rs`, and what is special for one inside of the daemon in `collect/src/lib.rs`; an external plugin in
`../plugins/nd-plugin/src/lib.rs`; an endpoint in `api/src/lib.rs`; the logs in `log/src/lib.rs`.

## An option of `netdata.conf`

Reading an option also registers it: `/netdata.conf` lists each option that was read, with the default of its **first** reader,
in the order of the reads. So read an option once, at one place, at each start, also when the feature is off.

1. Choose the place by the section; a new owner looks for an option by it.

   | The option | Is read in |
   |---|---|
   | of an engine that can be used alone, in its own section (`[ml]`, `[health]`, `[promql]`, `[statsd]`, exporting.conf, `[plugin:…]` of a module or plugin) | the crate of the engine, as `MlConfig::load` |
   | needed before the logger runs: `[directories]`, `[logs]`, the user, threads and host of `[global]` | `config/src/sections/` |
   | any other | `netdatad/src/settings/<section>.rs` (the head of `settings.rs` says more) |

   The parts of the daemon (`netdatad/src/parts/`) read no option: they call a function of `settings`, or take a value
   of `Settings`. The default of an option that follows from the machine is computed where the option is read.
2. Read it with a typed getter of `Config` (`config/src/ini/values.rs`), such as `get_duration_seconds`.
3. Pass the value to the engine in its settings struct. Crates have no global configuration. For the model:
   `netdatad/src/settings/db.rs` -> `settings` in `parts/model.rs` -> `nd_model::Settings`; what is
   needed for each sample is copied to `Shared` in `model/src/points.rs`. Tests use `Settings::default()` and
   name only what they are about.
4. Tests: one in the engine for the effect. `netdatad/tests/netdata_conf.rs` compares what the daemon reads of the main
   sections with the file of C, and shows a new option there as `only ours`: make an exception for it. The test
   `netdata_conf_is_as_stored` keeps the whole file of the daemon (`netdatad/tests/daemon/kept.rs` says how to store it).
5. Describe it in the user documentation, `src/daemon/config/README.md` or the page of the feature.

## An endpoint

Follow `api/src/lib.rs`. Then give it its data in `site()` of `netdatad/src/parts/web.rs`, which has all engines in
`agent`.

## Samples that do not show

`ARCHITECTURE.md`, "The way of a sample", has the list of places to look at, in their order. The Function
`netdata-metrics-cardinality` and `/api/v1/contexts` show what the catalogue knows.

## A new engine

1. Make the crate `agent/<name>`. Add it to `members` and to the dependencies in `src/crates/Cargo.toml`, and to
   `netdatad/Cargo.toml`. It must not know `netdatad`: for what it needs of the daemon, it defines a trait, and the daemon
   implements it. It uses `tracing` to log.
2. Make `netdatad/src/parts/<name>.rs` and add it to `parts/mod.rs`. Copy the form of `parts/statsd.rs`: the head says what the part
   needs, what it gives, what it runs, and when it starts and stops. Give it `start(parts, agent)`, and `open(...)` too, with the
   engines that it needs, if other parts need it before it can run.
3. Run its work through `Parts` in `netdatad/src/frame.rs`. The same call says how it stops:

   | The work | Use |
   |---|---|
   | waits for the network or for time | `Parts::task` |
   | blocks for a short time, now and then | `Parts::every_blocking` |
   | goes on until there is no more, in pieces | `Parts::while_blocking` |
   | must run at each tick of the clock | `Parts::ticking` |
   | works all the time | `Parts::thread` |
   | has something to store when it ends | `Parts::thread_that_stores`: one step tells it to end, a later one waits for it |
   | is ended by the crate itself | `Parts::on_stop`, `Parts::on_stop_blocking` |

   `thread`, `thread_that_stores` and `ticking` get a name for the thread. Its prefix goes into `PREFIXES` in
   `pulse/src/process.rs` (a new subsystem also into `SUBSYSTEMS`), or its processor time counts as `other`. The kernel keeps 15
   bytes of a name.
4. Choose the `Step` of the stop in `netdatad/src/shutdown.rs`: not after the step of a part that it writes to. In the
   same step, the part that started later stops first. Do not add a step: crash reports use the names.
5. Call it in `netdatad/src/boot.rs`. If it has an `open`: in `open`, after all that it needs, with a field in `Agent`. A part that
   keeps the hosts gets them there, before there is one. In `start`: before those that need it to run, and in the last group if it
   brings work. `agent.localhost` is there then. Say why at the call if another place would be wrong. The test
   `the_stop_is_in_the_stored_order` has the order of the stop: add the part.
6. If it has to hear of hosts and charts: a field in `ModelHooks` in `parts/model.rs`, which `boot.rs` fills, and a call in each hook that it
   needs. It is then made with `open` before the model. `host_changed` is called for new hosts, for those restored at the start,
   for the local one, and again for each change: expect repeats, and check `REMOVED` (`model/src/hooks.rs`). If it keeps data on
   them: a new `SlotId` in `model/src/slots.rs`; those with data on dimensions come first, up to `DIMENSION_SLOTS`.
7. If it has charts about itself: `nd_pulse::Figures`, filled in `parts/pulse.rs`.

## Another end for a part

Change the `Step` in its module. Within a step, parts stop in the reverse order of the calls in `boot.rs`, except in the steps where
`Step::is_together`. The limit of time is in `Step`; one that is not finished then is dropped and named in the status file. What
blocks needs `on_stop_blocking`, because a limit has no effect on code that blocks a task. Do not leave it to `Drop`: the engines
and the model hold each other until the process ends, so theirs never runs.

## A time grouping

Add its row in `timegroup/src/grouping.rs`: the variant, its names and what the executor and the answers need to know. One more
percentage of a method that is there needs nothing else. A new method is a new `Method`: the compiler then asks what options
it takes (`Method::options`) and how it reduces a row (`Aggregator::new` in `timegroup/src/aggregator.rs`).

The lists that are written by hand have tests that name what is missing:

| List | Test |
|---|---|
| alerts: `TIME_GROUPS` in `health-engine/src/definition/lookup.rs`, and there `has_condition`, `has_operand` | `health/src/rules/groupings.rs` |
| the configuration page of alerts: `src/health/schema.d/health%3Aalert%3Aprototype.json` | the same |
| MCP: `TIME_GROUPS` and `NUMERIC` in `mcp/src/tools/query.rs`, the `enum` in `mcp/src/tools/tools.json` | the tests of `mcp/src/tools/query.rs` |
| what each grouping reads and answers | `registry` in `timegroup/tests/c_values.rs` |

Describe it for users where the others are: `src/web/api/queries/README.md`, `src/web/api/netdata-swagger.yaml`
and `src/health/REFERENCE.md`.

## Smaller things

- **A collector**: the guides. The file goes to `collect/src/modules/linux/` or `freebsd/`, or to `common/` when both use it, and
  into `ALL` in the `mod.rs` of each system that has it. A new chart also needs its user documentation
  in the `metadata.yaml` of the C plugin whose name it has (`src/collectors/`).
- **A Function of the daemon**: a closure over `Invocation` with `nd_functions::local`, registered on the `HostFunctions` of the
  local host. Examples: `introspect/src/lib.rs`, `collect/src/modules/linux/functions.rs`.
- **A command of streaming, child to parent**: `command.rs`, `parser.rs`, `write.rs` in `plugin-proto`; the parent applies it in
  `ingest/src/session.rs`, or passes it on through `Outward`. **Parent to child**: `parent.rs`, `write.rs` in `plugin-proto`, and
  `streaming/src/send/commands.rs`. Old peers do not know it: add a bit in `stream-proto/src/capabilities.rs` and send it only to
  those who have it. C must agree on the bit.
- **An option of alerts in `health.d`**: the parser is in `src/crates/health-engine`; what needs the data of the daemon is in
  `health/src/node.rs`.
- **A command of `netdatacli`**: the list in `netdatad/src/commands.rs`, and `Commands::on` in the part that does it.

## Rules for the code

- No global state. A part gets what it needs as arguments.
- No `unwrap`, `expect`, `panic!` or unchecked index outside tests. Lines of plugins and peers, requests, files and answers of
  servers can have any content: they must never cause a panic, nor memory without a limit.
- `unsafe` only in a small module, with a `SAFETY` comment. A system call that is sound wherever it is made goes to `sys/`
  (`nd-sys`). Every other crate that needs no `unsafe` forbids it at the head of its `lib.rs`.
- What the system knows (memory, processors, threads, identity, sockets) is asked through `sys/`, which has one module for each
  system under the same names. No other crate looks into `/proc` or has a `cfg` for a system for such a question.
- Libraries return typed errors and log with `tracing`. Only `netdatad` may end the process, with `fatal!`.
- No lock is held over I/O, over a call into another engine, or over an `await`. The order of locks is written where they are.
- What blocks does not run on a worker of the runtime (`netdatad/src/frame.rs`).
- A panic must cost one request, plugin or child, not the daemon: work that loops catches it and goes on ([decision
  33](DECISIONS.md)).
- Files, protocols and answers stay compatible with C. "The same" is what users and other programs can see
  ([decision 11](DECISIONS.md)). Put a difference on purpose into `DECISIONS.md`.
- Comments say why. The first line of a file is `// SPDX-License-Identifier: GPL-3.0-or-later`.

## Tests

```sh
cd src/crates
cargo test -p nd-ingest                     # one crate
cargo test -p netdatad --test daemon        # starts the daemon, each time with directories of its own
cargo clippy -p nd-ingest --all-targets
cargo fmt --check
```

Tests need no root, no network and no C daemon. What C does is recorded in fixtures. `netdatad/tests/as-root.sh` runs in a
container and tests what the daemon does as root.

To compare with a C daemon: `api/examples/compare.rs` sends the same requests to two daemons, `collect/tools/compare_charts.py`
compares the charts of the collectors, and `tests/query-corpus` tests the answers of queries. Give each daemon its own
directories and port, set `DISABLE_TELEMETRY=1`, and `crash reports = off` in `[global]`: a test must send nothing to anybody.
