# Architecture of the agent

The map of `src/crates/agent`: the Netdata daemon in Rust. It says which crate does what, how data goes through them, and what
runs when. What the words mean, and how a metric is stored and forgotten, is in [CONCEPTS.md](CONCEPTS.md). How to change
something is in [CONTRIBUTING.md](CONTRIBUTING.md). Why things are as they are is in [DECISIONS.md](DECISIONS.md).

`netdatad` builds one program, `netdata`. It collects metrics, or takes them from plugins, applications and other agents
("children"). It stores them, evaluates alerts, answers the HTTP API, sends the metrics on to a parent, and talks to Netdata
Cloud. The files, protocols and answers are those of the C daemon in `src/`. The inner design is not.

## The crates

A crate uses only crates of its own layer and of those above it in this table. None knows `netdatad`. Each package is named
`nd-<directory>`, except `netdatad`. The head of each `lib.rs` says how the crate is used.

| Layer | Crates |
|---|---|
| Values, machine | `base` value types; `text` formats and patterns; `files` opening files as root; `sys` all that the system is asked, one module for each system (Linux, FreeBSD, macOS, Windows), and calls without a safe wrapper; `storage` traits of a storage engine; `system-info` machine and build; `cli` the program `netdatacli` and its protocol |
| Formats, tools | `plugin-proto` lines of plugins and of streaming; `stream-proto` handshake, compression, `stream.conf`; `cloud-proto` protobuf of Cloud; `ml-core` maths and format of the models; `timegroup` averages, percentiles, ...; `perfdata` the performance counters of Windows, from the bytes of the registry; `config` ini files; `tls` what the TLS clients share; `collect-framework` how a collector is written, here and in the plugins of `../plugins`; `sqlite` opens and migrates the databases; `log` the logs; `status-file` how the last run ended |
| Stores | `dbengine` samples on disk; `memdb` samples in memory; `metadata` hosts, charts, dimensions in SQLite; `registry` agents that a browser has seen |
| Services | `functions` calls of Functions; `process` plugins and scripts; `http` web server; `mqtt` transport to Cloud; `cloud` claim and connection; `ml` training and detection; `query` samples to a table; `weights` correlations; `promql` PromQL and its API |
| Live data | `model` hosts, charts, dimensions, and how a value becomes a stored sample |
| Over the live data | `ingest` lines to the model; `streaming` to and from other agents; `contexts` catalogue of all that has samples; `promql-store` what PromQL reads; `health` alerts of `health.d`; `alerts` alerts of `alerts.d`; `exporting` to other databases; `collect` the built-in collectors, over `collect-framework`; `statsd`; `dyncfg` configuration from the dashboard |
| Outside view | `api` endpoints; `mcp` Model Context Protocol; `cloud-nodes` what Cloud learns of the nodes; `introspect` Functions about the agent; `pulse` charts about the agent |
| Program | `netdatad` joins all of them, one module of `src/parts/` for each engine |

The external plugins are in `../plugins`. Those written in Rust collect with `collect-framework` too; `../plugins/nd-plugin` is
what makes a program of it.

Some engines come from crates outside this directory: `netdata-health-engine` (`../health-engine`), `netdata-alert-rules`
(`../alert-rules`) and `netdata-promql-engine` (`../promql-engine`).

## Linux, FreeBSD, macOS and Windows

- **A crate that differs has one pair of modules**, `unix` and `windows`, with the same names. `lib.rs` (or `main.rs`) picks one,
  and the rest of the crate calls `system::...` with no `cfg`. The head of a `windows.rs` says what is different there.
- **Calls of Windows** are in `sys/src/windows` (`nd-sys`), or, for what only one crate asks, in the `windows` module of that
  crate, such as `process/src/windows` and `log/src/windows`. They use the crate `windows-sys`. Each `unsafe` block is small and
  says why it is sound; above them all is safe.
- **What needs no system** (parsing, decisions, states) is written outside of these modules, so that its tests run on Linux.
- **What may hang** on Windows (WMI, the spooler, dead shares, accounts of a domain) runs on a thread of its own with a time
  limit.
- **Collectors** of Windows are modules of the daemon in `collect/src/modules/windows`. Most read performance counters: `perfdata`
  reads the bytes of the registry, `collect-framework` (`perf`) asks for them. How to add one is at the head of
  [`mod.rs`](collect/src/modules/windows/mod.rs).
- **Paths** of Windows and of MSYS (`/c/dir`, `/etc/netdata`) are both read from the configuration (`config/src/paths.rs`):
  the C agent runs on MSYS, and its users have such paths in their files. We ship nothing of MSYS.

### Windows: service and console

One program is both (`netdatad/src/windows.rs`). The service manager runs it as the service `Netdata`
(`netdatad/src/windows/service.rs`); started at a prompt, it runs in the console, and Ctrl-C stops it. The service reports
"Running" only when the daemon is ready, and rising checkpoints during a long stop. Requests to stop come from the service
manager or the console (`requests.rs`). There are no signals, so reloading and new log files are asked for with `netdatacli`,
which talks to a named pipe that only SYSTEM and administrators may open (`netdatad/src/windows/channel.rs`,
`cli/src/windows.rs`).

### Windows: event log

The logs go to the event log by default (`log/src/windows`), under the publisher `Netdata`, to the channels `Netdata/Daemon`,
`Netdata/Collectors`, `Netdata/Access` and `Netdata/Health`. The manifest and the messages are in `log/event-log`, and the
installer registers them. Lines that the event log does not take go to files.

### Windows: record of a crash

There are no signals. `status-file/src/windows/crash.rs` has a thread of its own that waits for a crash, writes the record with
the stack, and lets the process die of its exception. A panic that ends the process, and `abort()` of C, go the same way.
The names of the frames need the PDB files of the build.

### Unix: record of a crash

The handlers of the deadly signals are in `netdatad/src/unix/sys.rs`. They write the record with the stack
(`status-file/src/unix`), which the next start reads, and let the process die of its signal. What they read from the registers
differs by system: `sys/src/*/signals.rs`. systemd or launchd then starts the daemon again.

### macOS

It is a Unix, and uses the modules `unix`. Apple Silicon only, macOS 14 or newer. What is different:

- **Calls of macOS** are in `sys/src/macos` (`nd-sys`), or, for what only one crate asks, in the `macos` module of that crate.
- **Collectors** are modules of the daemon in `collect/src/modules/macos`. The list `ALL` of its `mod.rs` has all of them;
  `disk.io` is in `disks.rs`.
- **Rights.** launchd starts the daemon as root, and it becomes the user `netdata` (`netdatad/src/unix/privileges.rs`). What
  needs root is in plugins that are setuid: see the table of [the plugins](../plugins/README.md).
- **The service** is `system/launchd/netdata.plist.in`. `system/install-service.sh.in` installs it, and
  `packaging/installer/netdata-uninstaller.sh` removes it.
- **No copies of the process.** The frameworks of Apple do not work after a `fork()` without an `exec()`. A start without `-D`
  starts the program again, and that process is the daemon from the beginning (`netdatad/src/unix/background.rs`).
- **Some calls start threads**, such as the one for the groups of a user. They come after the last step that needs a process with
  one thread.
- **The names of a crash** come from the headers of the loaded images (`status-file/src/unix/macho.rs`), and the walk over the stack
  follows the frame pointers.
- **`fsync()` leaves data in the cache of the drive.** `nd_sys::sync_to_medium` is for files that must not be lost,
  `nd_sys::sync_to_drive` for those that are written often.
- **`open()` with `O_CREAT`** can say that there is no such file when several make it at once: `nd_sys::unix::open_shared` tries
  again.

## Life of a plugin

An external plugin is a program that prints charts and samples. The daemon supervises it in
[`process/src/plugins`](process/src/plugins); `netdatad/src/parts/collectors.rs` starts the supervisor.

1. **Found** (`discovery.rs`). Files named `*.plugin`, `*_plugin` or `*-plugin` in the plugin directories. The search is
   repeated every `[plugins] check for new plugins every`. A file name is taken once; the first directory wins. Of
   `ipmi.plugin` and `freeipmi.plugin` only one runs.
2. **Switched.** `[plugins] <name>` turns it on or off; the default is `enable running new plugins`. `slabinfo` and `otelcol`
   are off unless switched on.
3. **Started** (`supervisor.rs`). A shell runs it with its `update every` and `command options` of `[plugin:<name>]`, and with
   the `NETDATA_*` variables. `ingest/src/handler.rs` reads its stdout. Its stderr goes to the log.
4. **Disconnected** when its output ends or cannot be parsed, when it is silent for two intervals (at least 120 s), or when the
   daemon stops. It gets `QUIT` and then the signals.
5. **Started again or given up** (`policy.rs`). It is given up until the daemon restarts when it sent `DISABLE`, when a signal
   other than SIGTERM, SIGPIPE or a SIGKILL from outside ended it, when it failed and never collected anything, or after more than 10 runs in a row
   that collected nothing. Else it starts again after one interval, or after ten if the run failed or it never collected.

On Windows (`process/src/windows`) the same supervisor works with these differences:

- Plugins are files named `*.plugin.exe`, `*_plugin.exe`, `*-plugin.exe` or `*.plugin`. No shell starts a program: the words of
  `command options` are its arguments. PowerShell and batch files run too, shell scripts do not: see
  [decision 45](DECISIONS.md).
- Each child is started with `CreateProcessW` in a job object of its own, with only its three standard handles. All that it
  starts ends with the job, and the job ends when the daemon is gone, however that happens.
- To stop a plugin the daemon writes `QUIT`, closes its stdin, waits, and then ends the job. Nothing else reaches it. A plugin
  of Rust stops at `QUIT` or at the end of stdin (`../plugins/nd-plugin/src/input.rs`).
- There are only exit codes. The code of a crash counts as a crash, and the code of an end that the daemon asked for as a
  stop (`process/src/rules`).

## The way of a sample

```text
plugin                          child                       built-in collector: collect/src/modules/
  | process/plugins/lines.rs      | http, then                |   model.rs (HostSink)
  v                               v streaming/receive/        | statsd: statsd/src/model.rs
ingest/src/handler.rs           accept.rs, connection.rs      |   (HostCharts)
  |                               |                           |
  +-------------> ingest/src/session.rs                       |
                  one line at a time; ingest/src/collect.rs   |
                  keeps the values until END                  |
                          |                                   |
                          v                                   v
        model/src/collect.rs: one update of a chart, with the chart locked
        raw.rs, calculate.rs   collected here: raw value -> rate, gap or value
        points.rs              from a child (BEGIN2, SET2): the value is calculated already
        store.rs               both: tier 0, and the larger points of the higher tiers
              |                  |                       |
              v                  v                       v
        dbengine/engine/     hooks: contexts, ML    streaming/send/live.rs -> outbox.rs
        collect.rs           (parts/model.rs)       -> task.rs -> the parent
              | queue.rs, writer.rs
              v
        files of the tier
              |
              v  contexts (which metrics) + dbengine/engine/query.rs (their samples)
        query::execute -> api/src/data -> chart
```

When a chart is empty, look in this order:

1. **Did it arrive?** `process/src/plugins/supervisor.rs` logs starts and ends of plugins, `streaming/src/receive/` those of
   children. An unknown or broken line ends the session, with a line in the log.
2. **Was it refused?** The log has a warning with the chart and the reason for the first refused sample of a connection, then a
   sum by reason at most once a minute (`ingest/src/refusals.rs`). For the children of a parent the Function
   `netdata-streaming` has them in the column `InRefused`, and `netdata.streaming.in.refused` shows them by reason.
3. **Was it stored?** The engine logs lost pages (`dbengine/src/engine/queue.rs`). The model logs a clock that was set
   back, at which charts start again (`model/src/collect.rs`).
4. **Is it listed?** `/api/v1/contexts` shows what the catalogue has. Queries see nothing else.
5. **Did it go to the parent?** While a chart replicates, it sends no live samples. See below.

## The way of a request

```text
http::Server -> Front (netdatad/src/parts/web.rs) -> api::Site -> Router (api/src/table.rs) -> endpoints/<name>.rs
     threads,        STREAM goes to streaming,          the node,      path, access           parse, run
     limits, TLS     WebSocket to mcp                   rights
data queries:  api/src/selection.rs (contexts: which metrics) -> query::execute -> api/src/data (writes the answer)
PromQL:        promql -> promql-store -> contexts, dbengine::engine::series
from Cloud:    cloud/src/query.rs -> cloud-nodes/src/queries.rs -> api::Site
```

The endpoints are in `nd-api`. `site()` of `parts/web.rs` makes them, with one function for each group, and gives them what
they need; what comes from the daemon itself is behind small traits (`parts/web/for_api.rs`). Heavy requests wait for one of a
few threads, by turns of the clients; light ones have their own.

## The way of an alert

The two kinds are separate engines. They share the notification script, the silencers and the way to Cloud.

| | `health.d` (crate `health`) | `alerts.d` (crate `alerts`) |
|---|---|---|
| Rule files are read by | `configuration.rs`, `rules.rs` | `files.rs`, `config.rs` |
| Evaluated by | thread `HEALTH`, `round.rs`: host after host | thread `HEALTH[PROMQL]`, `entry.rs`, `schedule.rs`: rule after rule |
| What takes long | | `slow.rs`, on `HEALTH[SLOW<n>]` |
| One pass over a node: get the data, decide, store, notify | `node.rs`; tier 0 of one chart, by `query` | `entry.rs`; PromQL over all nodes |
| What is raised is decided by | `netdata-health-engine` | `netdata-alert-rules` |
| History | `log.rs`: `health_log`, `health_log_detail` in `netdata-meta.db` | `store.rs`: `alerts.db` |
| Notification | `messages.rs`, most urgent first -> `process/src/scripts.rs` | `mail.rs`, `post.rs` -> `process/src/scripts.rs` |
| To Cloud | `cloud.rs`, `cloud/queues.rs`: `alert_queue` waits a while, then `aclk_queue` | `cloud.rs`: into the same tables |
| Seen by the API | `shown.rs`, `answers.rs` | `published.rs`, `readers.rs`; joined by the trait `OtherAlerts` |

An event is stored before anybody is told. If the database of `health.d` refuses it, people are told all the same, and the row is
tried again. `netdatad/src/parts/cloud.rs` calls `Health::tell_cloud` each second, for both kinds; the message then goes out by
`cloud-nodes/src/alerts.rs`. Cloud compares a sum
of all alerts of a node with that of the agent; if they differ, it gets a snapshot (`health/src/cloud.rs`).

## Streaming: history first, then live samples

Each chart has this dialogue on its own, after the handshake of the connection:

```text
child (streaming/src/send)                         parent (streaming/src/receive, ingest)
-------------------------------------------------------------------------------------------
CHART, DIMENSION, ...
CHART_DEFINITION_END first last now  ----------->  ingest/replicate.rs: what do I lack?
   chart.rs                                        definition_end -> window
                                     <-----------  REPLAY_CHART id start_streaming after before
commands.rs -> turns.rs: waits for its turn
replicate.rs, answer.rs: threads REPLAY[n] read
RBEGIN, RSET ... , REND              ----------->  replay_begin, replay_set, replay_end
                                                   more to ask for? REPLAY_CHART again
REND with start_streaming = true     ----------->  the chart is live
BEGIN2, SET2 ..., END2  (live.rs)    ----------->  ingest/collect.rs
```

- The last answer is made with the chart locked, and the chart goes live under the same lock. So each sample is either in the
  history or sent live: none is lost, none comes twice (head of `streaming/src/send/chart.rs`).
- What the child knows of a parent belongs to one session. After a new connection it knows nothing, and all starts again.
- Without replication (`capabilities.rs` in `stream-proto`), a chart is live after its definition.
- Collectors never wait for the network. They write to `outbox.rs`; if it overflows, the connection ends and starts again.

## Threads

The rules are at the head of `netdatad/src/frame.rs`. `pulse/src/process.rs` maps the names to subsystems for the charts.

| Name | Owner | May it block? |
|---|---|---|
| `netdata` | `netdatad`: signals, the main loop | no |
| `WORKER` | the tokio runtime. Its few workers run tasks, its many blocking threads have the same name | tasks no, blocking threads yes |
| `STREAM` | `streaming`: the connections of children, a runtime of its own | no |
| `REPLAY[n]` | `streaming`: reads history for a parent | yes |
| `WEB*` | `http`: runs the endpoints | yes |
| `ACLKSYNC`, `ACLKQRY` | `cloud-nodes`: tells Cloud of the nodes; `cloud`: its queries | yes |
| `P[...]`, `CGDISCOVER`, `PROFILER[n]` | `collect`: collectors; `netdatad`: a source of test data, off by default | yes, but late means a gap |
| `STATSD_FLUSH` | `statsd` | yes |
| `HEALTH`, `HEALTH[...]` | `health`, `alerts` | yes |
| `TRAIN[n]`, `ML[detect]` | `ml` | yes |
| `DBENGINE`, `-W<tier>`, `-C*`, `-R*`, `-N` | `dbengine`: maintenance, writer of a tier, builders of extents, readers, the one that tells of rotation | yes |
| `METASYNC` | `metadata`: the only writer of the metadata | yes |
| `LOG[files]`, `LOG[others]` | `log` | yes |
| `PULSE` | `pulse` | yes |
| `EXIT_WATCHER`, `CRASHER` | `netdatad`: ends a shutdown that hangs; writes the crash report | yes |

## Start and stop

1. `netdatad/src/start.rs`: what must happen while there is one thread: logs, configuration, lock, status file, sockets, change
   of user. The head of the file has the order and the reasons. The result is a `Ground`.
2. `netdatad/src/boot.rs`: `open` makes the engines and loads the hosts, `start` lets each part work. Read it from top to bottom:
   it is the list of what exists, and its order is that of the start: stores first, then the engines, then the hosts, and at last
   all that brings work: web server, plugins, connections. `Agent` has all engines. A part gets it in `start`; an engine gets in
   `open` only what it needs, and does not know `Agent`. The engines get `nd_model::Hosts` when they are made. It is empty then, and
   refuses hosts until `model::open` has connected the engines. `run` in `netdatad/src/daemon.rs` calls both, and then waits for
   signals and commands.
3. At the stop, `Parts` runs what the parts gave to `on_stop`, `task`, `thread` and the like. The order is that of `enum Step` in
   `shutdown.rs`: first what brings work, last what stores it. Within a step, parts stop in the reverse order of their start; in
   `RefuseWork`, `Maintenance` and `ExportersHealthWeb` they stop together. The names of the steps are those of C, so that
   crash reports of both speak of the same thing.
4. Each step has a time limit, and `EXIT_WATCHER` ends the process if all takes too long.

## How the model tells the engines

`nd_model::Hooks` is one trait with a method for each event: a chart was made, a dimension goes, a host was archived.
`ModelHooks` in `parts/model.rs` implements it and calls the
engines. The comment at each method says who gets the event, and why
others do not.

- One trait, not a list of listeners: the order of the engines matters, and it can be read in one place.
- Some hooks run with a chart locked. The docs of the trait (`model/src/hooks.rs`) say which. They must not wait or lock another
  chart. The others can come late: an object can have the flag `REMOVED` by then.
- Hooks tell the metadata only of rows that have to go. For what is new or changed the model sets flags such as `METADATA_UPDATE`,
  and `parts/metadata/pending.rs` looks for them each second, so that thousands of changes make one transaction.
- Data of an engine about a chart are in a slot of the chart (`model/src/slots.rs`), and go with it. So most engines need no hook
  for the end of a chart.
- Model and engines hold each other. `Hosts::unconnected` makes the model without hooks, for the engines. `Hosts::connect` gives
  it the hooks, once, before the first host. Hosts and charts have a copy of them, so a sample looks for nothing. The section
  "The circle" in `parts/mod.rs` says why `Drop` is not a place for the work of a shutdown, and the one after it what else is
  connected later.
