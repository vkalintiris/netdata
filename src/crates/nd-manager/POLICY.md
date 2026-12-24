# The shipped policy

`policy.json` says which programs `nd-manager` starts, and with what. This explains each entry. JSON has no comments, so
change the two together. `tests/shipped.rs` proves the entries with the real programs, and `tests/release_files.rs`
checks that the systemd unit allows what they need.

## Rules for all programs

- `path` is relative to the release that `nd-manager` was started with. It resolves `--release` once, so a manager that
  runs keeps its release when the link to the active one moves.
- Nothing is setuid and no file has capabilities. A program that runs as `netdata` gets its capabilities as ambient ones.
- Before Linux 4.3 there are no ambient capabilities. There the programs that run as `netdata` get none, as if the system
  had none to give, and only the entries with uid 0 work in full. `nd-manager` says so in its log.
- `capabilities` must all be there, or the program does not start. `optional_capabilities` are given as far as the system
  has them. Of `first_of`, the first set that the system has is given. An empty last set makes it optional.
- A capability is required only if the program does nothing useful without it. Containers and hardened units often lack
  some, and a program must not lose all its metrics for the part that needs the one that is missing.
- `dac_override` is the second choice after `dac_read_search`, because Docker gives a container only `dac_override`.
- The Agent passes variables only if `caller_env` lists them. No variable with a path is accepted for a program with
  privileges: `nd-manager` sets `NETDATA_*_DIR`, `PATH`, `SSL_CERT_FILE`, `HOME`, `TZ` and `LC_ALL` itself, from its
  own environment.
- `stop_seconds` stays at the default for plugins: they have nothing to save. It means nothing for `netdata`: the Agent
  may need long to save its database, and the service manager has a limit that an administrator can change.

## Variables of the service: `service_env`

The files of `go.d.plugin`, `wmi.plugin`, `ipmi.plugin` and `netdata-otelcol` can refer to `${env:NAME}`, and the
documentation says that the name is one from the environment of the service. Such a program gets the environment that
`nd-manager` itself was started with. The Agent has no part in it, so an Agent that was taken over cannot add a variable.

Never passed on: what the service manager meant for `nd-manager` only (`NOTIFY_SOCKET`, `WATCHDOG_*`, `LISTEN_*`,
`MAINPID`), and, except to the Agent, what changes the code that runs (`LD_*`, `MALLOC_*`, `GLIBC_TUNABLES`,
`GCONV_PATH`, `BASH_ENV`, `ENV`). Variables that `nd-manager` sets win over those of the service.

What remains:

- These programs see all the secrets of the service, as they do today. Others no longer do.
- `nd-manager` trusts who writes the unit. That user is root already.
- The Agent sees the variables too, because alert notifications and custom plugins may need them.
- A variable set in `netdata.conf` under `[environment variables]` no longer reaches these programs. It has to move to a
  drop-in file of the unit.

`service_env` is refused for entries with uid 0.

## CA certificates

The OpenSSL of a release has no certificates of its own to fall back on, and does not read the `openssl.cnf` of the
system, which can have settings that only the OpenSSL of the system knows. So `nd-manager` sets `SSL_CERT_FILE` for all
programs: to the bundle of the system if it finds one, or else to that of the release. If the administrator set
`SSL_CERT_FILE` or `SSL_CERT_DIR` in the unit, it sets nothing.

## Files of setuid plugins

What a plugin wrote while it was setuid belongs to root, and it cannot change it as `netdata`. `go.d.plugin` then refuses
to receive SNMP traps, for example. So `nd-manager migrate`, and the entry point of the container image, give all files of
root in the directories under `/var/cache`, `/var/lib` and `/var/log` to `netdata`.

At each start, `nd-manager` creates those of the four directories (cache, lib, log and run) that are missing. It gives the
first three to `netdata` if they belong to root, with all files in the first one, and with those directly in the others, in
`registry` and in `cloud.d`, whoever has them. Earlier Agents did the same while they were root. The directories that
`netdata.conf` names are treated the same, if nobody but root can have written that. It follows only links that nobody but
root can change, and gives away no file that has more than one name. The directory above may belong to a group that can write
there, such as `/var/log` on Ubuntu, but not to a group of the Agent, and those further up only to root.

## Programs

| Program | Why it needs what it has |
|---|---|
| `netdata` | `net_bind_service` for ports below 1024. `no_new_privs` is off because alert notifications start setuid mail programs and `sudo` |
| `apps.plugin` | `dac_read_search` for `/proc/PID/fd` and `io` of other users, `sys_ptrace` for the same files, which also check for it |
| `debugfs.plugin` | `dac_read_search` for `/sys/kernel/debug`, `audit_control` for the state of the audit subsystem |
| `slabinfo.plugin` | `dac_read_search` for `/proc/slabinfo` |
| `perf.plugin` | `perfmon` for events of all processors; `sys_admin` where the kernel or the unit has no `perfmon`. Debian and Ubuntu set `kernel.perf_event_paranoid` above 2, where only `sys_admin` helps: there it delivers nothing, as with the file capability of today |
| `systemd-journal.plugin` | `dac_read_search` for journal files |
| `network-viewer.plugin` | As `apps.plugin`, to find the process of a socket, and `sys_admin` to enter network namespaces |
| `nfacct.plugin` | `net_admin` for netlink |
| `ipmi.plugin` | `dac_override`: `/dev/ipmi0` belongs to root, and is opened for writing. It is optional, because a BMC on the network needs no privileges. It replaces `freeipmi.plugin`, which has no entry |
| `wmi.plugin` | `net_raw` for `ping: yes` |
| `go.d.plugin` | `dac_read_search` for files such as SMBIOS tables, `net_raw` for ping, `net_admin` for WireGuard, `net_bind_service` for SNMP traps. `no_new_privs` is off because it starts tools that are setuid or setgid themselves, such as `postqueue` |
| `local-listeners` | As `apps.plugin`, to find the process of a socket. `go.d.plugin` does not ask for other namespaces, so no `sys_admin` |
| `ndsudo` | It checks for uid 0 and becomes root for the tool, so `setgid` and `setuid`. `dac_override` for the sockets of chrony and Varnish; `sys_admin` for NVMe and device mapper; `sys_rawio` for SMART; `net_admin` for `ethtool` modules |
| `otelcol.plugin` | Nothing. It starts `netdata-otelcol` |
| `netdata-otelcol` | `net_bind_service` for receivers below 1024 |
| `cgroup-network` | uid 0, to enter namespaces: `sys_admin` and `sys_chroot` for `setns`, `sys_ptrace` for `/proc/PID/ns`, `dac_read_search` for `/proc/PID/fdinfo` on older kernels |
| `ebpf.plugin` | It checks for uid 0. `sys_admin` loads and attaches programs on every kernel, so `bpf` and `perfmon` are not needed. `sys_resource` raises the limit of locked memory, which it insists on. `dac_override` opens the socket of the Agent that tells about containers |
| `ebpf-go.plugin` | As `ebpf.plugin`, and: `chown` gives its shared memory to the Netdata account, whose plugins refuse that of others; `dac_override` takes over what a killed one left; `net_raw` captures DNS; `sys_resource` matters only before kernel 5.11, but there everything depends on it |
| `ebpf-dev.plugin` | `sys_admin` loads and attaches its programs, `net_raw` captures DNS. It refuses to run with an effective uid other than the real one, so it is not `setuid` |
| `xenstat.plugin` | See below |

Limits other than the default:

- `ndsudo`, 200 at a time. `go.d.plugin` runs each job on its own, and each disk, controller or volume is a call. A call
  over the limit fails and its metric has a gap.
- `netdata-otelcol`, 64. Each pipeline job is one process, and a second one while its file is validated.
- `cgroup-network`, 16. The Agent runs one for each container that it finds.
- `netdata`, 1. Two Agents would use the same database.

## Only in installations from source

No release has the programs with `only_from_source`: they need libraries that a release does not have, or are experiments.
`nd-release` refuses a release that has one, so an entry here gives a release nothing. `netdata-installer.sh` can build
them.

`xenstat.plugin` was never tried with these privileges, because nothing here has a Xen host. Before, it was setuid root.
From its code and that of the Xen libraries this is certain:

- It opens `/dev/xen/privcmd`, `/dev/xen/hypercall` and the socket of xenstored. The driver of `/dev/xen/privcmd` checks no
  capability, only who may open the file. The device files and the socket belong to root, so the entry has uid 0.
- `libxencall` allocates its buffers with `MAP_LOCKED`. That fails above the limit for locked memory without `ipc_lock`.

`dac_override` is a precaution: `libxenstat` also connects to sockets that QEMU made in `/var/run/xen`, and says nothing if
it cannot. Both capabilities are optional, so the plugin starts without them. Only the unit of an installation from source
with this plugin allows `ipc_lock`.
