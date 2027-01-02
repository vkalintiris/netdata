# The plugins and helper programs in Rust

This is the map of `src/crates/plugins`: the programs that take the place of the C plugins and helpers when the build has
`ENABLE_RUST_PLUGINS=On`. What each one does, and how, is at the head of its `main.rs` or `lib.rs`; read that first. How the
daemon runs a plugin is in [ARCHITECTURE.md](../agent/ARCHITECTURE.md), "Life of a plugin".

## Programs

Each crate has the name of its directory. "Rights" is how the program is installed on Linux, or on macOS when only macOS has
it; `caps` are file capabilities, and where they cannot be set the program is setuid root. "setuid" programs are owned
`root:netdata` with mode 4750.

| Installed as | Crate | Collects or does | Systems | Rights, and what bounds them | Begin at |
|---|---|---|---|---|---|
| `apps.plugin` | `apps-plugin` | processes, users, groups; Function `processes` | Linux, FreeBSD, macOS, Windows | caps `dac_read_search`, `sys_ptrace`; setuid on FreeBSD and macOS. Keeps its caller to what the caller may read | `src/main.rs` |
| `apps-jvm-reader` | `apps-jvm` | reads the counters of one JVM for apps.plugin | Linux | none. A child with no capabilities and a system call filter | `src/lib.rs` |
| `cgroup-network` | `cgroup-network` | network interfaces of a container | Linux | setuid. Trusts nothing of its caller | `src/main.rs` |
| `cups.plugin` | `cups-plugin` | printers and jobs, over IPP | Linux, FreeBSD, macOS | none | `src/main.rs` |
| `debugfs.plugin` | `debugfs-plugin` | fragmentation, zswap, power, sensors, audit | Linux | caps `dac_read_search`, `audit_control` | `src/main.rs` |
| `ebpf.plugin` | `ebpf-plugin` | what eBPF programs count in the kernel | Linux | setuid. Ends at once when it is not root | `src/lib.rs` |
| `freeipmi.plugin` | `freeipmi-plugin` | sensors and events of the BMC | Linux, FreeBSD | setuid. Loads `libipmimonitoring` | `src/main.rs` |
| `local-listeners` | `local-listeners` | listening programs, for go.d discovery | Linux | setuid. Arguments only choose what is printed; starts no program | `src/main.rs` |
| `log2journal` | `log2journal` | log lines to journal entries | Linux, FreeBSD, macOS, Windows | none | `src/main.rs` |
| `macos-logs.plugin` | `macos-logs-plugin` | the unified log, as the Function `macos-logs` | macOS | setuid. Opens no path and starts no program | `src/main.rs` |
| `nd-run` | `nd-run` | runs a command without privileges | Linux, FreeBSD, macOS | none. It only lowers rights | `src/main.rs` |
| `ndsudo` | `ndsudo` | runs commands of a fixed list as root | Linux, FreeBSD, macOS | setuid. On macOS it refuses programs that others than root can change. The list is `src/commands.rs`; root is laid down while arguments are read | `src/main.rs` |
| `network-viewer.plugin` | `network-viewer-plugin` | sockets and topology, as Functions | Linux, FreeBSD, macOS, Windows | setuid from the installer; DEB and RPM set caps `sys_admin`, `sys_ptrace`, `dac_read_search` | `src/main.rs` |
| `nfacct.plugin` | `nfacct-plugin` | nfacct objects, connection tracking | Linux | setuid | `src/main.rs` |
| `perf.plugin` | `perf-plugin` | performance counters | Linux | caps `perfmon`, else `sys_admin` | `src/main.rs` |
| `slabinfo.plugin` | `slabinfo-plugin` | kernel slab caches | Linux | caps `dac_read_search` | `src/main.rs` |
| `systemd-cat-native` | `systemd-cat-native` | sends entries to a journal | Linux, FreeBSD, macOS, Windows (no journal of the host there) | none | `src/main.rs` |
| `systemd-units.plugin` | `systemd-units-plugin` | Function `systemd-list-units` | Linux | none | `src/main.rs` |
| `xenstat.plugin` | `xenstat-plugin` | Xen host and domains | Linux | setuid. Loads `libxenstat` | `src/main.rs` |

Two more programs are for Windows only: `windows-events-plugin` (installed as `windows-events.plugin.exe`, the event log of
Windows) and `netdata-claim` (`NetdataClaim.exe`, which writes the claim of the installer into `claim.conf`).

## Windows

A build with `ENABLE_RUST_PLUGINS=On` for Windows has `apps.plugin`, `network-viewer.plugin`, `windows-events.plugin`,
`log2journal`, `systemd-cat-native` and `NetdataClaim`. `nd-run` and `ndsudo` are not built: Windows has no setuid.

- A crate that differs has a pair of modules, `unix` and `windows`, with the same names. Calls of Windows are in the `windows`
  module or in `nd-sys`.
- Nobody sends a signal. A plugin stops at `QUIT` or when its stdin ends, and `nd-plugin` does both. All that it starts is in
  its job and ends with it. See [Life of a plugin](../agent/ARCHITECTURE.md#life-of-a-plugin).
- How to check the code from Linux is in [CONTRIBUTING.md](../agent/CONTRIBUTING.md#windows).

## Shared crates

| Crate | What it is |
|---|---|
| `nd-plugin` | what makes a program a plugin: start, output, stop, options, Functions |
| `nd-plugin-test` | the daemon's reader of plugin lines, and a bench for charts, for tests |
| `exec-helpers` | what `nd-run` and `ndsudo` share; a security boundary, keep it small |
| `netlink` | netlink dumps |
| `local-sockets` | sockets with their processes, also of containers |
| `app-groups` | the rules of `apps_groups.conf` |
| `cgroup-rules` | container, service or user of a cgroup |
| `user-names` | names of users and groups |
| `ebpf-shm` | the shared memory that `ebpf-go.plugin` writes |
| `hwmon` | hardware sensors and `sensors.conf` |

The plugins also use crates of `../agent`, such as `nd-collect-framework` (modules and charts), `nd-sys` (what the system is
asked), `nd-text`, `nd-config`, `nd-log` and `nd-tls`.

## A new plugin

Read the head of [`nd-plugin/src/lib.rs`](nd-plugin/src/lib.rs). It has a whole plugin, its `Cargo.toml`, and the parts to use.
The smallest real one is `slabinfo-plugin`. To install it, do in `packaging/cmake` what is there for `slabinfo-plugin`, and add
it to `NETDATA_RUST_PROGRAMS` in `packaging/cmake/Modules/NetdataOptions.cmake`.

## Tests

```sh
cd src/crates
cargo test -p slabinfo-plugin
cargo clippy -p slabinfo-plugin --all-targets
```

Run them as an ordinary user: some fail as root, because they check what root may not do or is not held to. To try `ebpf.plugin` against a real
kernel, `ebpf-plugin/examples/trial` needs root.
