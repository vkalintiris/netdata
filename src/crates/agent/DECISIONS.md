# Decisions

Choices that explain the code and that somebody could want to undo. Each says what is done, why, what it costs, and where to
change it. Comments in the code refer to them by number. The numbers never change; the missing ones are not about the code.

## What "the same as C" means

**6. Counters have page types of their own.** dbengine reads and writes the page types 3 to 5 for counters, for PromQL:
every dimension with the algorithm `incremental` is stored so, in all tiers, and no option turns it off. A C daemon
that does not know them shows gaps for these counters, and can lose gauges that lie in the same extent. When it builds the index
of a file, they stay lost after another upgrade: keep a copy of the database before going back (from the code of C, not tried).
Code: `dbengine/src/page`.

**7. Database files have equal values, not equal bytes.** Each daemon must read what the other wrote. C has no fixed bytes: two
runs of it differ.

**8. Files of dbengine that seem invalid are set aside, not deleted.** They get another name, and the log says it. A fault in our
check must not destroy history. Cost: they use disk space until somebody removes them. Code:
`dbengine/src/format/recovery.rs`.

**11. Compare by meaning.** What users can check is the same as in C. Exact bytes count only where another program parses or
matches them. Quirks and faults of C are not copied, unless a client depends on them. Example: a stream API key with
characters after the UUID is refused.

## Structure

**9. Database files are read with `pread`, not mapped.** A mapped file that gets shorter kills the process with a signal, and Rust
has no safe way out of that. The page cache is our own. Code: `dbengine/src/engine/file.rs`, `cache.rs`.

**12. How the model is built.** Tiers belong to a host, since children can have other ones than the daemon. Removal and revival of a
chart happen under its lock. Streaming gets one object for each update of a chart (`UpdateStream`). Readers see
the last values without a lock. PromQL and alerts read pages through the engine and not through the traits of `nd-storage`,
because one series goes over several tiers.

**33. A part that panics is started again.** The panic is caught at the smallest piece that can be given up: a request, a plugin,
a connection, an exporter. It is logged, and tried again after a pause that grows. One bad input must not end all monitoring.
A panic at the start, or in work that nobody catches, still ends the daemon, because data could be wrong. It needs unwinding:
never build with `panic = "abort"`. Code: one place in each part; `netdatad/src/frame.rs`.

## Start, user, build

**24. `-p` and `-t` count also after `-c`.** C ignores them there. A service file with a stale `-p` can therefore change the
port. Code: `netdatad/src/cmdline.rs`.

**26. A TLS key that only root can read is used.** It is read before the change of user, so HTTPS works, and plain HTTP gets the
usual redirect. In C such a key fails and the agent serves plain HTTP. Code: `netdatad/src/start.rs`.

**27. A static build trusts the certificates that the static C build trusts.** They are in the directory of the bundled OpenSSL,
which the installer links to the store of the system or to the bundled list. Only static builds look there. All TLS clients of the
daemon use `nd_tls::system_roots`, so that they trust the same.

**28. glibc gets one arena for each processor, up to a limit, and unused memory goes back.** With the one arena of C, the threads of
large queries wait for each other, because we take memory in smaller pieces. Small devices keep the values of C. Code:
`malloc` in `netdatad/src/settings/global.rs`, `netdatad/src/memory.rs`.

**42. Free memory at the end of an arena is kept up to 1 MiB.** C gives it back from 32 to 128 KiB on. An answer of some 100 KB then
went back after each request, and the next one got it again page by page. Small devices keep the value of C. Code:
`TRIM_THRESHOLD` in `netdatad/src/settings/global.rs`.

**30. A daemon that cannot become the configured user goes on as root, wholly.** It logs that at level `critical`. To refuse the
start would stop containers that run this way today. Never half: user and groups change together or not at all. Code:
`netdatad/src/unix/privileges.rs`.

**32. A daemon that is root does not start while links of other users are in its directories.** The files there are its own. The
message names the links, and says how to keep them: `chown -h root`. Code: `netdatad/src/unix/privileges.rs`, rules in
`files/src/lib.rs`.

**35. Static builds use mimalloc.** The allocator of musl has one lock, which costs several times the processor time under parallel
requests. Cost: more memory at the peak, about twice. Builds with glibc keep its allocator. Code: `netdatad/src/main.rs`.

## Network

**16. TLS is rustls.** No C library reads untrusted input, and there is nothing to ship. Cost: no TLS below 1.2; `tls ciphers`
only gives a warning; a certificate that is verified needs a name in SAN and version 3 of X.509. Code: `tls`, `http`, `mqtt`,
`streaming`.

**41. Children that connect start at once.** C lets one start every 100 ms in each thread while it is not busy. Without a pace 500
children are back in 1 s instead of 13. Cost: the highest use of memory is up to a quarter above that of C, and for this moment
a small request can wait half a second. Not measured with more than 500. Code: `streaming/src/receive`.

**17. Exporting does not verify certificates.** As C: receivers with a certificate of their own would stop working after the
update. Code: `tls_without_verification` in `exporting/src/send.rs`.

**22. Exporting waits for the answer of an HTTP receiver.** So it can send a refused batch again. A request that was written whole
counts as sent when no answer comes in time, or the same batch would go out for ever. Cost: less throughput than C when a receiver
is slower than the interval. Code: `exporting/src/send.rs`.

**29. A plugin that floods its stderr is slowed down.** Its lines are read at a limited rate, and then the plugin waits, as at any
full pipe. The alternatives fill the disk or hide lines from who debugs the plugin. Code: `Limits` in `process/src/stderr.rs`.

## Windows

**43. Native programs of Microsoft's target.** `x86_64-pc-windows-msvc` with the C runtime linked in: no MSYS and no DLL beside
our programs. Windows 10 and Server 2016 or newer. The GNU target of UCRT64 has no maintainers, and its debug data cannot be
read by the tools of Windows. Cost: the PDB files of each release must be kept, and no code may depend on MSVC so that the
target can change.

**44. Directories, service and names stay those of the C agent**, so that one installer replaces the other and the way back
stays open. Paths of MSYS in files of users are read; files of users are not rewritten. Code: `config/src/paths.rs`,
`sys/src/install.rs`.

**45. No shell on Windows.** Nothing of MSYS2 is in our installer, and the daemon looks for no bash either, so `alarm-notify.sh`
and other shell scripts do not run there. Alerts still work and reach Netdata Cloud, one line in the log says what is missing,
and programs, PowerShell and batch files of users run. Cost: the agent itself sends no notifications there, as the C agent does.
`edit-config` is a PowerShell script. Code: `is_supported` in `health/src/windows.rs`, `process/src/windows/program.rs`.

**46. Secrets are restricted.** The agent and the installer restrict `etc\netdata` and `var\lib\netdata` to SYSTEM,
administrators and the owner, as modes do nothing on Windows. Cost: reading them by hand needs an elevated prompt. Code:
`restrict` in `netdatad/src/windows.rs`, `packaging/windows/netdata-rust.wxi`.

**47. Children live in job objects**, made before they run, so that none stays behind a daemon that is gone. There is no
SIGTERM: a stop is `QUIT`, a closed stdin, a wait, then the end of the job. Code: `process/src/windows`.

**48. Processes of apps.plugin come from `NtQuerySystemInformation`**, one call with all numbers and the creation time, without
opening each process. Microsoft may change it; Task Manager and its like use it. Code: `plugins/apps-plugin/src/system/windows`.

**49. The collectors of Windows are modules of the daemon**, as they are a thread of the C daemon: a safe parser of the
performance data (`nd-perfdata`, tested on Linux), the calls in `nd-sys`, one table for each object. PDH is used only where the
registry gives wrong values, as for SMB shares.

**50. A role that is installed later is found without a restart**, and charts of what is gone end. Code:
`collect-framework/src/perf`, `collect/src/modules/windows`.

## macOS

**51. Paths, prefix, service label, account and program names are those of the C agent**, so that each installs over the
other. Apple Silicon only, macOS 14 or newer.

**52. TLS reads `/etc/ssl/cert.pem`, not the Keychain**, as the OpenSSL of the C package does. Authorities of a company go
where the configuration names them. Code: `tls/src/unix.rs`.

## Alerts

**18. An alert that is still raised is notified again after a restart.** As C, and also when its last message was delivered: twice
does less harm than never. Code: `LAST_SENT` in `health/src/log.rs`.

**19. When the CLEAR of an alert was sent before a restart, it is not sent again after it.** C repeats it. A CLEAR that was not sent
yet still goes out.
Code: `health/src/log.rs`.

**23. Notifications go out by urgency, a limited number at once.** CRITICAL, WARNING, CLEAR, repetitions; in order within one alert.
C starts all scripts at once. A script that started is not run again, also when it fails. One that could not be started is
tried again. Code: `health/src/messages.rs`.

## What users notice

Other differences from C on purpose, for who compares the two.

- **Not there**: the query plan in debug answers and `sig` of the Google format; most charts about the inside of the daemon;
  `-W unittest` and other words for developers; upload of crashes to Sentry (the status file reports them).
- **Limits**: `web server max sockets` and the number of statsd TCP clients are enforced; too much memory for answers gives 503 with
  `Retry-After`; dbengine drops its oldest unwritten pages when the disk is too slow for long, and says so.
- **Numbers in `netdata.conf` with a leading 0** are decimal.
- **The stop** has only the steps of C that have something to do here, so its log and the status file list fewer.
- **A second daemon** with the same directories does not start.
- **`netdatacli ping`** answers when the start is over.
- **Lookup of an alert over a time without samples** gives NaN, not 0.
- **Counters**: after a change of the algorithm or a step of the clock there is a gap, not a spike.
- **An obsolete chart** stops at once, and not only when it is removed.
- **MCP** follows its specification: wrong types are converted or refused, a failure of a tool is a result with `isError`.
