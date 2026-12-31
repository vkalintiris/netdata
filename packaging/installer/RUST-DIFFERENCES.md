# How the Rust agent differs from the C agent

This page is for those who switch to the [Rust daemon or plugins](/packaging/installer/methods/manual.md#the-rust-daemon-and-plugins).
The files, protocols, metrics and API answers are meant to be those of the C agent. These are the differences that you can
notice.

## Before you switch

- To go back to an older C daemon, keep a copy of the database from before. The older daemon can show gaps for data that
  the Rust daemon wrote.
- After you go back to the C daemon, users of the dashboard of an Agent may have to sign in again.
- TLS needs version 1.2 or newer, and `tls ciphers` only gives a warning. A certificate that is verified needs a subject
  alternative name and X.509 version 3.
- A number with a leading `0` in a configuration file is decimal. `-p` and `-t` also count after `-c`.
- A stream API key with characters after the UUID is refused.
- Self-monitoring charts about the inside of the C daemon, such as `netdata.memory_buffers`, are not there. Check your
  own alerts and dashboards.
- Not there: Sentry uploads, `-W unittest` and other words for developers, the query plan in debug answers, and `sig` of
  the Google data format.

## The daemon

- `web server max sockets` and the limit of statsd TCP clients are enforced. A query that needs too much memory gets 503
  with `Retry-After`. A disk that is too slow for long makes the database drop its oldest unwritten data, with a log line.
- Database files that seem damaged are set aside and not deleted. They use disk space until you remove them.
- A second daemon on the same directories does not start. `netdatacli ping` answers when the start is over.
- A TLS key that only root can read is used, so HTTPS works.
- Alerts: a lookup without samples gives no value, not 0. After a restart, a CLEAR that was sent is not sent again.
  Notifications go out by urgency, a limited number at once.
- After a change of the algorithm, or a step of the clock, a counter has a gap and no spike. An obsolete chart stops at once.
- Exporting waits for the answer of an HTTP receiver, so a slow receiver gets fewer batches.
- After a restart of a parent, its children connect at once.
- A plugin that writes very much to its log output is slowed down.
- The charts of a mount point keep their interval when it answers late one time. Two late answers one after the other make
  them slower, as one does with the C daemon.
- The monitor process of a Podman container (`conmon`) has no charts. With the C daemon, it can take the place of the
  container.
- Charts that the kernel does not feed are not made, where the C daemon draws zeros.
- MCP converts or refuses wrong types, and marks a failure of a tool with `isError`.

## apps.plugin

- A program that hangs when asked for its disk usage keeps its last rate for a short time, then shows 0.
- Target `kernel` holds only kernel threads and their helpers.
- Functions: a filter with a bad number gets 400. All sockets of an MPTCP connection are listed.
- On FreeBSD the work of short-lived processes is counted, so page faults are higher, and `fds_open_limit` has a value.

## cgroup-network, local-listeners, network-viewer.plugin

- Some interface pairs and some addresses are judged differently: 169.254.0.0/16 counts as private.
- Sockets that are bound but do not listen are not listed. Sockets without a known process show their network namespace.
- The `network-connections` table answers 504 when it is late and 413 when it is too large.
- On FreeBSD the table shows the real TCP states and more columns.

## cups.plugin

- It does not need libcups. It can log in to a local server, but not with a password or Kerberos.
- A failed request gives a gap, where the C plugin reports zero.

## debugfs.plugin

- One mistake in `sensors.conf` leaves out only that line or file.
- While a sensor reports a fault, it has a gap and the state is fault. Two chips with the same name have their own charts.
- Fragmentation shows as many orders as the kernel has.

## ebpf.plugin

- "calls/s" are per second at every update frequency.
- The values of the `task_exit` and `task_close` contexts of services are exchanged. Check your own alerts on them.
- Some charts that stay at 0 or are empty with the C plugin on some kernels have values.
- The first charts come after 3 to 5 seconds, and then all of them.
- Disk latency is drawn for whole disks, not for partitions.
- `maps per core = no` and `lifetime` are ignored.

## freeipmi.plugin

- The sensor cache is in the cache directory of Netdata.
- The event log is read after the first sensors, so that the two do not disturb each other at the start.

## log2journal and systemd-cat-native

- `log2journal` is stricter with its options, and ends with 1 when the disk is full.
- `systemd-cat-native` has no SOCKS proxies and no keys with a passphrase. It leaves out field names that a journal does
  not accept, and entries with more than 1,024 fields.

## nd-run and ndsudo

- `ndsudo` refuses unknown arguments, and the `smartctl` device types `jmb39x`, `jms56x` and a few others.
- Commands get no extra open files of the caller.

## nfacct.plugin

- `netfilter.netlink_expect` has the dimensions `created`, `deleted` and `new`.
- Without the right to read connection tracking, the plugin disables itself.

## perf.plugin

- With an `update every` above 1 second, "per second" charts are rates per second, not the count of the interval.
- Charts begin one interval later. An interval without a measurement is a gap.

## xenstat.plugin

- A domain without a memory limit has no `maximum`.

## systemd-units.plugin

- When systemd does not answer, the Function says so with status 503. Without systemd, there is no Function.
