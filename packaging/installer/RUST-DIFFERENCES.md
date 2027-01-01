# How the Rust agent differs from the C agent

This page is for those who switch to the [Rust daemon or plugins](/packaging/installer/methods/manual.md#the-rust-daemon-and-plugins).
The files, protocols, metrics and API answers are meant to be those of the C agent. These are the differences that you can
notice.
Windows has [its own part](#windows) at the end.

## Your stored data

The Rust daemon uses the configuration files, the database and the directories of the C daemon. You convert nothing.

Before you switch, stop Netdata and copy the cache and library directories. By default they are `/var/cache/netdata` and
`/var/lib/netdata`, and a static installation has them under `/opt/netdata`. On a parent, the history of all its children
is there too.

**Going back is not free.** The C daemon of today cannot read how the Rust daemon stores counters: metrics that are made from a number
that only grows, such as CPU time, disk traffic and network traffic. No option changes this. After you go back:

- Counters show gaps for the time that the Rust daemon ran.
- Other metrics of that time can be lost too.
- Some of them stay lost if you switch to the Rust daemon again.

Data that the C daemon wrote before the switch is not changed. If you must have a database without these gaps, restore
your copy. You then lose what was collected after the switch.

To go back, install the C daemon again: run the installer without the two options, or install the published package or
static build.

## Before you switch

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
- A daemon that runs as root does not start while its directories contain links that other users own. The message names
  the links and tells how to keep them.
- A TLS key that only root can read is used, so HTTPS works.
- Alerts: a lookup without samples gives no value, not 0. After a restart, a CLEAR that was sent is not sent again.
  Notifications go out by urgency, a limited number at once.
- After a change of the algorithm, or a step of the clock, a counter has a gap and no spike. An obsolete chart stops at once.
- Exporting waits for the answer of an HTTP receiver, so a slow receiver gets fewer batches.
- After a restart of a parent, its children connect at once. For this time the parent can use up to a quarter more
  memory than the C daemon, and a small request can wait for half a second.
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

- `ndsudo` refuses unknown arguments and `smartctl` device types that are not in its list. The types `jmb39x` and
  `jms56x` (JMicron RAID bridges) are refused, also in forms such as `sat+jmb39x,0`. If `extra_devices` of the go.d
  `smartctl` collector uses such a type, you get no data for that disk.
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

## Windows

For Windows, the Rust agent is an installer that you
[build yourself](/packaging/windows/WINDOWS_INSTALLER.md#build-the-installer-with-the-rust-daemon-and-plugins). It has the
daemon and the plugins together: you cannot take one without the other. It uses the directories, the service name, the
configuration files, the database and the Cloud identity of the C agent, and needs Windows 10, Windows Server 2016 or newer.
[Your stored data](#your-stored-data) applies too; on Windows, copy `var\cache\netdata` and `var\lib\netdata` below the
installation directory. Installing one over the other works in both directions and keeps your files. A failed upgrade to the
Rust agent keeps the old one. A failed installation of the C agent leaves no agent, as it always did: run an installer again.
Removal leaves only your configuration and data.

### Know this first

- **Going back to the C agent leaves gaps in your history**, for example in network traffic: see
  [Your stored data](#your-stored-data). Copy the two directories in an elevated prompt.
- **`alarm-notify.sh` is not there**, so the agent itself sends no alert notifications. Netdata Cloud does. You can name
  a program or script of your own (`.exe`, `.ps1`, `.bat`, `.cmd`) in `script to execute on alarm` of `[health]`.
- **Nothing of MSYS2 is installed:** no `msys2.exe`, no bash and no `curl`. `edit-config` is a PowerShell script with the
  same arguments, which opens Notepad; `edit-config.cmd` starts it from any prompt.
- **You need an elevated prompt** ("Run as administrator") for `edit-config`, for `netdatacli`, and to read `etc\netdata`
  and `var\lib\netdata`.
- **Exchange is not verified:** the collector has never run against an Exchange server. Check its charts against
  Performance Monitor. `exchange.http_proxy_avg_auth_latency` is shown in seconds.
- **An automatic update task** that installs the published installer puts the C agent back over yours. Turn it off.

What [Before you switch](#before-you-switch) and [The daemon](#the-daemon) say applies as far as it is not about Linux.

### Files and paths

- You can write paths as `C:\dir` or in the MSYS form `/c/dir`, and `/etc/netdata` still means the directory of the
  installation. The agent writes the Windows form and does not rewrite your files.
- A file with a byte order mark, as Notepad can save it, is read whole. A UTF-16 file is refused with an error.
- `etc\netdata` and `var\lib\netdata` are private: only SYSTEM, administrators and the owner can read them.
- After you go back to the C agent, it logs one "Unknown file" for each database tier (the `.lock` file).

### Service, commands and logs

- `netdatacli` works only with the agent that came with it. After `netdatacli shutdown-agent` the service stays stopped;
  the C agent was started again by Windows after a minute.
- The service shows "Running" only when the API answers, and a start that fails is reported as failed. `-d` and `-u` have
  no effect.
- A service that you run under an account other than SYSTEM needs rights of its own on `etc\netdata` and
  `var\lib\netdata`. Give them once, after the first start as SYSTEM.
- The event log has the same publisher, channels and event ids. `wel` in `netdata.conf` means `etw`. The installer sets the
  channels to 100 MiB, unless you set a size.
- In events, `UnixErrno` is empty and the error is in `WindowsLastError`. Lines of plugins keep their level.
- If the event log does not take lines, they go to files in the log directory, each at most 20 MiB with one old copy.
- After a crash, the status file names the cause, the function and the stack. On Windows Server 2016 the name of
  the thread is missing, and `netdata.thread_cpu` counts all threads as `other`.

### Plugins, scripts and environment

- Shell scripts (`.sh`) do not run, also when you install a bash: neither plugins nor scripts of alerts. `.exe`, `.com`,
  `.ps1`, `.bat` and `.cmd` run. Name a script of your own that is a plugin `NAME.plugin.ps1`, `NAME.plugin.bat` or
  `NAME.plugin.cmd`.
- `command options` of a plugin are plain options, not shell text: `$NAME`, `*` and `;` have no meaning.
- For plugins and scripts, `PATH` has the programs of Windows first and those of Netdata last, so
  `curl`, `find` and `sort` are those of Windows. Change it in `[environment variables] PATH`.
- `HOME` of a plugin is that of the account of the service.
- `nd-run.exe` and `ndsudo.exe` are not installed. A script of yours that calls them no longer works.

### Network, web and streaming

- The web server and statsd have no Unix sockets: they refuse them with a message. A child cannot reach a parent by `unix:`.
- `web server max sockets` is 16384 by default.
- Trusted certificates are those of the Windows store and those in the `anchors` directories of the installation.

### Charts and Functions

- Charts end when their thing is gone: a processor, NUMA node, thermal zone, certification authority, sensor, IIS site, pool
  or application.
- The temperature of the processor cores (`cpu.temperature`), which the C agent reads through the Netdata driver, is not
  collected.
- A value that cannot be read is a gap, not 0 or the last value. A second sensor with the same name is `<name>_2`.
- Time zone abbreviation and offset follow `[global] timezone`. At UTC, the abbreviation label is `UTC`.
- More options of `netdata.conf` take effect, such as `system ram`, `system swap` and `context switches`.
- IIS: recent failures of workers are a count, not a rate. The title of `iis.website_ftp_file_transfer_rate` is "Website
  file transfer rate".
- `requests` of `windows.http_service_queue_request_rate` is a rate, not the total since the start.
- Hyper-V storage: the queue length is an average, as Windows shows it. `normalized_throughput` is a rate, and the chart
  of the quota replenishment rate exists. Storage charts and the charts of AD FS query times have other units where the C agent
  shows a running total. Check your own alerts on them.
- SMB shares have no `_Total` row.
- SMB client and MSMQ charts start when their counters appear, without a restart. A role that you install later is found
  without a restart too.
- The `fsrm-quotas` Function is offered from the start and answers 503 until the quotas are read.

### Applications (apps.plugin)

- Processes that Windows protects, such as `csrss`, `services` and Defender, have their account, arguments and title. The
  title names their group: for example `app.csrss` becomes `app.Client_Server_Runtime_Process`, so four groups get new charts.
- The plugin of these charts is `apps.plugin`, not `apps.plugin.exe`. Change it in alerts of your own that name it.
- A service that starts after the plugin shows with its display name. An account that cannot be read is `Unknown`.

### Network viewer

- `network-connections` has the columns of Linux, which are more than before. Services of a process are under "Container /
  Service Name". Columns that Windows cannot measure (round trips, queues) are hidden at first, and an unknown number is empty.
- Kernel sockets belong to `System`, and some state names differ, such as "close" for "delete".
- The topology has no user numbers.
- When Windows does not answer, `network-protocols` gives 504 after 8 seconds, and the others come without service names.

### Windows events

- An event whose publisher is gone shows as "Event 12 of ..." with its id and publisher.
- After the clock was set back, a narrow time window near that moment can miss events.

### Faults that are gone

Some values are different because faults of the C agent are not repeated, such as disk I/O and page faults of applications
(which can be millions of times higher), interrupt time in `system.cpu`, processors above 64, and spikes in counters.
