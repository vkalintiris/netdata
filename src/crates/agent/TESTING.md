# How to test the agent

For everybody who adds or changes a test of the crates in `src/crates/agent` and `src/crates/plugins`. All commands run in
`src/crates`.

## Run tests

```sh
cargo test -p nd-query                       # one crate
cargo test -p nd-query --lib                 # only its unit tests
cargo test -p nd-query --test it values::    # one module of its integration tests
cargo test -p nd-query units_agree           # each test with this in its name
cargo test --workspace --exclude netipc --exclude netflow-plugin --no-fail-fast    # all, as CI does on Linux
cargo test -p netflow-plugin
```

The name of a package stands in its `Cargo.toml`: the crate `agent/query` is `nd-query`. Before you commit:

```sh
cargo test -p nd-query
cargo clippy -p nd-query --all-targets -- -D warnings
cargo fmt --check
```

Every test passes with `cargo test`, as an ordinary user, without a network, without a C daemon, beside other tests and on a
busy machine. A test that fails once in a while has a fault, or has found one. Find it with a loop, best while the machine is busy. If the
test is not yours, report it with its output; do not ignore it or give it a longer limit.

```sh
for i in $(seq 20); do cargo test -p nd-query --test it || break; done
```

## Where a test belongs

A test goes to the crate that promises the behaviour.

| Kind | Where | What it tests |
|---|---|---|
| Unit test | beside the code, in `src/` | One module with its private parts: a parser, a calculation, a state machine |
| Integration test | `tests/it/` | The crate as its users see it, through its public interface: data in, answer out |
| Program test | `tests/it/` of the crate that builds the program | What only a whole process shows: start, signals, output, exit code. Few, because they are slow |

If both would do, write an integration test: it stays when the code inside changes.

- **Unit tests** stand in `mod tests` at the end of the file while they are short. Longer ones get a file: `foo.rs` ends with
  `#[cfg(test)] mod tests;` and the tests are in `foo/tests.rs`. If they have several subjects: `foo/tests/<subject>.rs`.
- **Integration tests** of a crate are one program, `tests/it/main.rs`, with a module for each subject.
  [`query/tests/it/main.rs`](query/tests/it/main.rs) is a small one. A new file needs its `mod` line in `main.rs`, or it is not
  compiled. What several modules need is in `main.rs` or in a module of its own. Modules for one system have `#[cfg(...)]` there.
- A crate with one subject can have one file instead, such as `timegroup/tests/grouping.rs`.
- **Recorded data and other files** are in `tests/fixtures/` of the crate, for unit tests too. `.gitignore` leaves out `*.log`
  and more: try `git check-ignore -v FILE`. No names of real hosts or users, no addresses, no secrets.

Before you write a test, look for one that is there: read `tests/it/main.rs` and the module of your subject, and search for a word
of the behaviour in `src/`, `tests/it/` and `tests/fixtures/`. Much is covered by recorded cases, which have no test of their own.

## Names

The name of a test is a sentence that says what holds: `a_cpu_that_is_offline_does_not_move_the_others`,
`threads_change_nothing`. Not `test_parse`, `helpers` or `works`. A file is named after its subject.

Cases that differ only in their data are one table, with the case in the message. From
[`text/src/datetime/tests.rs`](text/src/datetime/tests.rs):

```rust
for &(text, expected) in cases {
    assert_eq!(parse_rfc3339(text), expected, "{text:?}");
}
```

## Helpers that are there

First look at what the tests of the crate have themselves, in `tests/it/main.rs` and beside the tests of the same subject. Then look
here, before you write one. Most of these are crates: add what you need to `[dev-dependencies]` as `nd-test = { workspace = true }`.
The head of each `lib.rs` lists all that it has.

| Crate | What it offers | Use it for |
|---|---|---|
| [`nd-test`](test/src/lib.rs) | waiting, a process for one test, a child that ends with the test, files from a table, a script to run (`write_program`), what is logged (`Log`, `on_each_line`), the requests that a pretended server gets (`HttpRequest`), random numbers, `has` | every crate |
| [`nd-model-test`](model-test/src/lib.rs) | hosts, charts, stored samples, contexts; comparison with answers of C | what reads or writes metrics |
| [`nd-cloud-test`](cloud-test/src/lib.rs) | a pretended Cloud, an MQTT broker, a TLS server, a proxy, all on the loopback interface | what connects to Cloud or speaks TLS |
| [`nd-plugin-test`](../plugins/nd-plugin-test/src/lib.rs) | the part of the daemon that reads plugins (`TestDaemon`); charts without their module (`Bench`) | plugins |
| `Rig` of `nd-collect` (in the daemon) or `nd-plugin` (plugins) | runs a collector over files and records its charts | collectors |
| [`Agent`](netdatad/tests/it/agent.rs), in `netdatad/tests/it` | a daemon with directories of its own | the program `netdata` |

A collector, from [`collect/src/modules/linux/interrupts.rs`](collect/src/modules/linux/interrupts.rs):

```rust
let mut rig = crate::Rig::start(&MODULE, host.path(), options).unwrap();
rig.collect().unwrap();
std::fs::write(&file, "  CPU0 CPU2\nLOC: 4 5  Local timer interrupts\n").unwrap();
rig.after(1).unwrap();
```

This is a unit test. Integration tests of collectors use `host`, `module` and `collected` of
[`collect/tests/it/host.rs`](collect/tests/it/host.rs).

The daemon, from [`netdatad/tests/it/collection.rs`](netdatad/tests/it/collection.rs):

```rust
let agent = Agent::new();
let running = agent.start();
wait_until("the chart of its memory", || {
    agent.json("/api/v1/charts")["charts"]["netdata.memory"].is_object()
});
running.stop();
```

- If two crates need the same helper, it goes into one of these crates. Do not copy it, and do not reach into another crate by a path.
- `nd-model-test` uses `nd-base`, `nd-storage`, `nd-memdb`, `nd-model` and `nd-contexts`. In the **unit** tests of those five the
  compiler sees their types twice, as "expected `Host`, found `Host`". Use an integration test there.
- Use the real parts of the agent. Replace one only where it needs a disk, a network or time.

## Wait for the event

No `sleep` to give something time: it is too short on a busy machine, and too long on all others. Wait for what you want to
see, with `wait_until` or `wait_for` of `nd-test`, in a task with `wait_until_async` or `wait_for_async`. The text says in the
failure what did not come. The limit is a minute and only ends a test that hangs, so it needs no other value.

A fault must make the test fail, not hang. So every wait has this limit: `in_time` and `in_time_async` for work that could hang,
`end_of` for a thread, `Running::end` and `Running::output` for a program. If threads go on until the test is done, `SetAtEnd`
tells them so also when the test panics. A script that only sleeps until the test ends it must sleep longer than the test waits,
or it ends by itself and the test passes without us.

- **"Nothing happens"** cannot be waited for. Cause something that comes later, wait for that, and look then.
- A short fixed wait is allowed only if it can miss a fault but never fail without one. A comment says so.
- Do not assert that something was fast. If work must not grow, count calls, bytes or allocations. Only where nothing can be counted,
  compare the processor time of a small and a large input with `nd_test::processor_time`, with much room between the good and the bad result.
  [`alerts/tests/it/growth.rs`](alerts/tests/it/growth.rs) does.
- If you take out an assertion of speed, something else must still fail when the code waits where it must not: for example, let the test
  do so many things that waiting for each of them takes longer than `nd_test::LIMIT`.
- If the code takes the time as an argument, pass it. A task without sockets and processes can have the paused clock of tokio:
  `#[tokio::test(start_paused = true)]`. This needs the feature `test-util` of tokio in `[dev-dependencies]`.
- To show that a limit does **not** fire, let the test wait longer than the limit, with the paused clock where that is possible.
  Otherwise give the limit some seconds, so that the work inside it succeeds on a busy machine.
- Let the system choose a port: bind to port 0 and ask the one who listens. A port that was free a moment ago may be taken.

## Tests that need a process of their own

All tests of one program run side by side as threads of one process. A test needs its own process if it changes or measures
what belongs to all of it: signals, environment variables, the user, open descriptors, memory, the number of threads, the
global log (the log of one thread does not need it: `Log::of_this_thread`). Put it into `nd_test::alone!`, as [`query/tests/it/threads.rs`](query/tests/it/threads.rs) does:

```rust
#[test]
fn threads_change_nothing() {
    nd_test::alone!(|| {
        // no other test runs in this process
    });
}
```

The program of the tests then starts itself again with only this test. For a process that is to crash, or to play another
part, use `nd_test::this_test!().as_part("name")` and ask `nd_test::part()`. An example is in
[`text/src/datetime/tests.rs`](text/src/datetime/tests.rs).

## Answers recorded from C

Files, protocols and answers must stay compatible with the agent in C. So many fixtures are what the C daemon wrote or answered,
and our code must give the same. Do not change such a file to make a test pass.

- A new recording says at the head of the test or of its `fixture.rs` which revision of C made it, and what C was given. Not all
  older ones name it.
- JSON is compared with `differences` and `Cases` of `nd-model-test`. `differences` names each place that differs, and `Cases`
  collects them. Its `end` fails with all cases that differ, and also if there was none. Without `end` nothing fails. From [`promql-store/tests/it/c_answers.rs`](promql-store/tests/it/c_answers.rs):

  ```rust
  let mut wrong = differences(body, &got, is_near);
  ...
  cases.add(url, wrong);
  ...
  cases.end();
  ```

- The last argument of `differences` accepts what may differ: times, rounding, and what we do otherwise on purpose. List the
  last kind in one place with the reason, as [`api/tests/it/known_differences.rs`](api/tests/it/known_differences.rs) does, and if users can see it in
  [DECISIONS.md](DECISIONS.md) too.
- **To record again**, there is no common tool. Build the C daemon, give it the input that the head of the test describes, ask it
  the same requests, and store the answers in the same form. Write the new revision into the head. Run that daemon as
  described [below](#compare-with-a-running-c-daemon).

Some files are our own output, kept so that no change goes unseen. Store them again and read the diff:

| File | Command |
|---|---|
| `netdatad/tests/fixtures/netdata_conf/served.*.txt`, one for each system | `NETDATA_STORE_CONF=1 cargo test -p netdatad --test it netdata_conf_is_as_stored` |
| `cloud-proto/src/generated` | `UPDATE_GENERATED=1 cargo test -p nd-cloud-proto --test generated -- --ignored` |

## What a machine may not have

A test must not end early and say "ok". If it needs something that most machines have, ask with `nd_test::has`. From
[`mqtt/src/net.rs`](mqtt/src/net.rs):

```rust
if !nd_test::has("IPv6", listener.is_ok()) {
    return;
}
```

Without it the test prints "not tested" and ends. If `ND_TEST_ALL=1` is set, it fails instead. CI sets it on Linux and macOS.
To run everything on your Linux machine with `ND_TEST_ALL=1` you need:

- an ordinary user with a second group, IPv6 on the loopback interface, `journalctl`, and a `/usr/bin/true` that is no link;
- the sensors library: `git submodule update --init src/collectors/debugfs.plugin/libsensors/vendored`, in the root of the repository;
- the eBPF programs, for `ebpf-plugin`: unpack the archive that `packaging/cmake/Modules/NetdataEBPFCORE.cmake` names, and set
  `NETDATA_EBPF_CORE_HEADERS` to the full path of the directory with the `*.skel.h` files. The job "Rust workspace tests" in
  `.github/workflows/rust-tests.yml` shows how.

## Ignored tests

If a test needs root, changes the machine, or is a measurement, it is `#[ignore = "..."]` with the reason. `cargo test` does not
run it, so it needs a line here. To see those of a crate: `cargo test -p nd-model -- --ignored --list`.

| Test | How to run it |
|---|---|
| `nd-cloud-proto`: the generated code is that of the `.proto` files | `git submodule update --init src/aclk/aclk-schemas` in the root of the repository, install `protoc`, then `cargo test -p nd-cloud-proto --test generated -- --ignored`. CI does it on Linux |
| `journal-log-writer`: a full file system | the command below |
| `systemd-cat-native`, `macos-logs-plugin`: the log of a Mac | on a Mac, as an administrator: `cargo test -p systemd-cat-native -- --ignored`, `cargo test -p macos-logs-plugin the_store_filters_as_we_do -- --ignored`, and the same with `readings_that_end_early_leave_no_thread` |
| `netflow-plugin`: measurements, databases of providers, and a run against GoBGP | see [its README](../netflow-plugin/README.md) and the comments at the tests |

The full file system is a small one in memory, which only this command sees. It needs no root where users may make namespaces:

```sh
cargo test -p journal-log-writer --no-run
unshare -r -m sh -c 'mount -t tmpfs -o size=24m tmpfs /mnt &&
    JOURNAL_SMALL_FS=/mnt cargo test -p journal-log-writer full_file_system -- --ignored'
```

**Measurements** are no tests: they print numbers, and nobody compares them for you. Run them in release, on a quiet machine:

```sh
cargo bench -p nd-query
cargo bench -p nd-weights
cargo test --release -p nd-collect cost_of_an_update -- --ignored --nocapture
```

Those in `benches/` use only the public interface. Others stand as ignored tests with the reason "a measurement", in `nd-api`,
`nd-collect`, `nd-health`, `nd-model`, `apps-plugin` and `macos-logs-plugin`. Run them in the same way. That of `apps-plugin` is for Windows, those of
`macos-logs-plugin` need a Mac and an administrator.

## Options of crates

`cargo test --workspace` builds without the optional features. Exporting to MongoDB has its own run, also in CI:

```sh
cargo test -p nd-exporting --features mongodb
```

## Other systems

Code for one system is tested on that system. Put what can be decided without the system into files that compile everywhere:
then their tests run everywhere too.

- **Linux and macOS**: CI runs the tests of each change.
- **FreeBSD and Windows**: CI does not run them. Run `cargo test -p CRATE` on such a machine for each crate whose modules for it
  you changed. From Linux you can check that the code for Windows compiles, tests included:
  see [CONTRIBUTING.md](CONTRIBUTING.md#windows).
- **Windows, on a machine that built nothing**: copy the test programs, and beside them the programs that they start:
  `netdata.exe` for `netdatad`, the example `health-notify.exe` for `nd-health`. For others a variable has the path:
  `CARGO_BIN_EXE_test-plugin` for `nd-plugin`, `CARGO_BIN_EXE_log2journal` and `CARGO_BIN_EXE_systemd-cat-native` for the crates of
  these names. Most tests look for fixtures at the path that they had at the build.

## As root

`cargo test` is for an ordinary user. What only root can show is in scripts:

| Script | What it does | Where |
|---|---|---|
| `agent/netdatad/tests/as-root.sh target/debug/netdata` | the files and users of a daemon that root starts | Linux with Docker. It works in a container without a network, which it removes |
| `plugins/exec-helpers/tests/as-root-macos.sh` | `nd-run` and `ndsudo` | a virtual Mac that is thrown away |
| `tests/install-macos.sh`, in the root of the repository | install, update, crash, restart and removal | the same |
| the example `trial` of `ebpf-plugin`; the head of `plugins/ebpf-plugin/examples/trial/main.rs` has its arguments | `ebpf.plugin` against the real kernel | a virtual Linux machine |

`packaging/installer/tests/test_macos_service.py` tests the service of macOS with a pretended launchd and needs no root.

## Compare with a running C daemon

- `api/examples/compare.rs` sends the same requests to two daemons.
- `collect/tools/compare_charts.py` compares the charts of the collectors.
- `tests/query-corpus`, in the root of the repository, tests the answers of queries.

Give each daemon its own directories and port. Set `DISABLE_TELEMETRY=1` in its environment and `crash reports = off` in
`[global]` of its `netdata.conf` **before the first start**: a test must send nothing to anybody.
