# How to change the agent

Read [ARCHITECTURE.md](ARCHITECTURE.md) first. Guides are in the code, with examples: a collector in
`collect-framework/src/lib.rs`, and what is special for one inside of the daemon in `collect/src/lib.rs`; an external plugin in
`../plugins/nd-plugin/src/lib.rs`; an endpoint in `api/src/lib.rs`; the logs in `log/src/lib.rs`.

A few words of Rust, if you come from C: a *crate* is a library or program with its own directory and `Cargo.toml`. A
*trait* is an interface, like a struct of function pointers. `cargo` builds and tests them.

## Build and run

You need the Rust toolchain of `src/crates/Cargo.toml` (`rust-version`) or newer, and a C compiler. In `src/crates`:

```sh
cargo build -p netdatad -p nd-cli      # target/debug/netdata and target/debug/netdatacli
```

This builds only the daemon. The installer builds and installs the whole agent, with the options `ENABLE_RUST_DAEMON` and
`ENABLE_RUST_PLUGINS`: see [The Rust daemon and plugins](/packaging/installer/methods/manual.md#the-rust-daemon-and-plugins).

Never run a build of yours with the directories or the port of an installed agent. Make a directory, set `T` to it, and in
it the directories `etc`, `stock`, `data`, `plugins`, `web`, `cache`, `lib`, `log` and `run`. Put this into
`$T/etc/netdata.conf`, with the full path in place of `/tmp/nd`:

```ini
[global]
    crash reports = off
    hostname = mytest
[directories]
    config = /tmp/nd/etc
    stock config = /tmp/nd/stock
    stock data = /tmp/nd/data
    plugins = /tmp/nd/plugins
    web = /tmp/nd/web
    cache = /tmp/nd/cache
    lib = /tmp/nd/lib
    log = /tmp/nd/log
    home = /tmp/nd
    registry = /tmp/nd/lib/registry
[web]
    bind to = 127.0.0.1:29999
[plugins]
    statsd = no
```

Then, as an ordinary user (`-D` keeps it in the foreground):

```sh
DISABLE_TELEMETRY=1 NETDATA_RUN_DIR=$T/run target/debug/netdata -D -c $T/etc/netdata.conf -P $T/run/netdata.pid
curl 'http://127.0.0.1:29999/api/v1/data?chart=system.cpu&after=-10'
```

The log is `$T/log/daemon.log`. Ctrl-C stops it. Without stock files and a dashboard, it has no stock alerts and no web
pages. The built-in collectors and the API work.

## Windows

The programs are built for `x86_64-pc-windows-msvc`. The [installer page](/packaging/windows/WINDOWS_INSTALLER.md#build-the-installer-with-the-rust-daemon-and-plugins)
says how to build an MSI on Windows. Where the code for Windows lives is in
[ARCHITECTURE.md](ARCHITECTURE.md#linux-freebsd-macos-and-windows).

From Linux you can check that the code compiles and passes clippy, with [cargo-xwin](https://github.com/rust-cross/cargo-xwin).
It gets the headers and libraries of Microsoft's SDK, about 1 GB at the first run, and Microsoft's licence applies to them.
Besides cargo-xwin you need the Rust target and the tools of LLVM in `PATH` (`clang-cl`, `lld-link`, `llvm-lib`,
`llvm-ar`, `llvm-rc`), because SQLite and other C code is compiled too. Debian keeps them in `/usr/lib/llvm-<version>/bin`,
which is not in `PATH`.

```sh
rustup target add x86_64-pc-windows-msvc
cargo install --locked cargo-xwin
cd src/crates
cargo xwin clippy --target x86_64-pc-windows-msvc -p netdatad -p nd-cli --all-targets
```

This runs no test. Tests of the `windows` modules need a Windows machine; put what can be decided without the system into
other files, whose tests run everywhere.

## A wrong value

Follow one chart, here `system.cpu` on Linux, from the kernel to the answer.

1. **Who makes it?** `/api/v1/chart?chart=system.cpu` names the plugin and the module: `proc.plugin`, `/proc/stat`.
   That is a built-in collector, `collect/src/modules/linux/stat/mod.rs` (FreeBSD and macOS: `processor.rs` in their directories). A chart id is
   written as two fields, `type_id: "system"` and `id: "cpu"`, so search for the title or the context, not for
   `system.cpu`.
2. **Is it read correctly?** The same file has the parser (`Cpu::parse`) and the dimensions. To see what the collectors
   give, without the daemon: `cargo run -p nd-collect --example record -- 5`.
3. **Is it calculated correctly?** A dimension has an algorithm (`percent_of_incremental` here). The model applies it:
   `model/src/collect/raw.rs` and `calculate.rs`.
4. **Is it stored and answered correctly?** Ask for the raw tier with `&tier=0`. If the stored values are right and the
   answer is wrong, look in `query/` and `api/src/data`.

For a chart of Windows, see "A new chart, or a wrong value" at the head of
[`modules/windows/mod.rs`](collect/src/modules/windows/mod.rs). For a chart of a child or a plugin, start at
`ARCHITECTURE.md`, "The way of a sample".

## A collector and a chart

First choose where it runs. Inside the daemon is for what is cheap to read from the system. Use a plugin for what needs
rights of its own or a library, or can hang or crash: see [the plugins](../plugins/README.md), "A new plugin".

For a collector inside the daemon:

1. Read the head of `collect-framework/src/lib.rs`: a whole module, with a static table of charts (`ChartDef`) and their
   dimensions. A new chart in a module that exists is one more entry in its table.
2. Read the head of `collect/src/lib.rs` for what is different inside the daemon (`proc_module`, `freebsd_module`, `macos_module`).
3. Put the file into `collect/src/modules/linux/`, `freebsd/` or `macos/`, or into `common/` when several use it. Add it to `ALL` in
   the `mod.rs` of each system that has it.
4. Test it with `Rig` and files in a temporary directory, as the tests in the modules do. Try it on this machine with
   `cargo run -p nd-collect --example record -- 5`.
5. A new module or option changes `netdata.conf`: see step 4 of "An option of `netdata.conf`".
6. Describe the charts for users in the `metadata.yaml` of the C plugin whose name they have (`src/collectors/`).

The sensors of a Mac are found, not listed: which name is of which part and unit is in
`collect/src/modules/macos/sensors/kind.rs`.

A collector of Windows goes into `collect/src/modules/windows`. For performance counters, follow the head of its
[`mod.rs`](collect/src/modules/windows/mod.rs), with `objects.rs` as the model.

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
4. Tests: one in the engine for the effect. `netdatad/tests/it/netdata_conf_of_c.rs` compares what the daemon reads of the main
   sections with the file of C, and shows a new option there as `only ours`: make an exception for it. The test
   `netdata_conf_is_as_stored` keeps the whole file of the daemon. Store it again and read the difference:
   `NETDATA_STORE_CONF=1 cargo test -p netdatad --test it netdata_conf_is_as_stored`. There is a second file for
   FreeBSD.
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
| what each grouping reads and answers | `names_find_methods_and_each_method_has_its_traits` in `timegroup/tests/grouping.rs` |

Describe it for users where the others are: `src/web/api/queries/README.md`, `src/web/api/netdata-swagger.yaml`
and `src/health/REFERENCE.md`.

## Smaller things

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
cargo test -p netdatad --test it            # starts the daemon, each time with directories of its own
cargo clippy -p nd-ingest --all-targets
cargo fmt --check
```

Tests need no root, no network and no C daemon. What C does is recorded in fixtures. `netdatad/tests/as-root.sh` runs in a
container and tests what the daemon does as root.

They run on Linux, FreeBSD and macOS. Run them on each system whose modules you changed: SQLite and other C code is compiled
too, so a check for another system needs its compiler and headers.

On macOS there are three more:

- `packaging/installer/tests/test_macos_service.py`: the launchd service, with a pretended launchd.
- `tests/install-macos.sh`: install, update, crash, restart and removal. Only in a virtual machine that is thrown away.
- `plugins/exec-helpers/tests/as-root-macos.sh`: `nd-run` and `ndsudo` as root. Only in such a machine too.

To compare with a C daemon: `api/examples/compare.rs` sends the same requests to two daemons, `collect/tools/compare_charts.py`
compares the charts of the collectors, and `tests/query-corpus` tests the answers of queries. Give each daemon its own
directories and port, set `DISABLE_TELEMETRY=1`, and `crash reports = off` in `[global]`: a test must send nothing to anybody.
