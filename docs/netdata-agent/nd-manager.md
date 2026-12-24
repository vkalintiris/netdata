# Manage the Agent with nd-manager

From version 3 on, the program `nd-manager` installs, updates and runs the Netdata Agent on Linux. This page is for
administrators of these systems.

:::note

Versions below 3 do not have `nd-manager`. macOS, FreeBSD and Windows do not have it in any version. There is no version 3 for
ARMv6 (`armv6l`) and 32-bit x86 (`i386`): these systems stay on version 2. In a container image, a new image is the update, and
the commands of `nd-manager` do not work there.

:::

## What it is

The package `netdata` (DEB, RPM) and the static archive contain only `nd-manager` and some small files. `nd-manager` then does
these tasks:

- It downloads the Agent and its plugins as one release, and verifies the signature of the release.
- It runs as the service `netdata`, and starts the Agent as the user `netdata`.
- It starts the plugins that need privileges, and gives each one only the privileges in its
  [list](/src/collectors/README.md#privileges). This list is a part of each signed release, and you cannot change it.
- It looks for new releases, installs them, and returns to the release before if a new one fails.

No file of Netdata is setuid or has file capabilities. The Agent never runs as root.

## Where the files are

| Path | Contents |
|:-----|:---------|
| `/usr/sbin/nd-manager` | The program |
| `/usr/sbin/netdata` | A short script. `netdata status` is the same as `nd-manager status` |
| `/usr/sbin/netdatacli` and other tools | Links to the tools of the active release |
| `/etc/netdata-manager/config.yaml` | The [settings](#settings) of `nd-manager`. Without this file, all settings have their defaults |
| `/var/lib/netdata-manager` | The installed releases. They need 1 to 2 GB. The file system must not have the option `noexec` |
| `/var/lib/netdata-manager/store/current` | A link to the active release |

These directories are the same as with the native packages of version 2: `/etc/netdata` (configuration), `/var/lib/netdata`
(identity and state), `/var/cache/netdata` (metrics) and `/var/log/netdata`. Static installations also use them from version 3 on,
and not `/opt/netdata`.

### Paths that changed

Many pages of this documentation name the paths of version 2. From version 3 on, use these paths:

| Contents | Up to version 2, native packages | Up to version 2, static | From version 3 on |
|:---------|:---------------------------------|:------------------------|:------------------|
| Plugins | `/usr/libexec/netdata/plugins.d` | `/opt/netdata/usr/libexec/netdata/plugins.d` | `/var/lib/netdata-manager/store/current/usr/libexec/netdata/plugins.d` |
| Stock configuration | `/usr/lib/netdata/conf.d` | `/opt/netdata/usr/lib/netdata/conf.d` | `/var/lib/netdata-manager/store/current/usr/lib/netdata/conf.d` |
| Stock data | `/usr/share/netdata` | `/opt/netdata/usr/share/netdata` | `/var/lib/netdata-manager/store/current/usr/share/netdata` |
| Your configuration | `/etc/netdata` | `/opt/netdata/etc/netdata` | `/etc/netdata` |

Do not change files below `/var/lib/netdata-manager`: the next release does not have your changes. Put your configuration in
`/etc/netdata` with [`edit-config`](/docs/netdata-agent/configuration/README.md), and your plugins in
`/etc/netdata/custom-plugins.d`.

### Run a plugin by hand

To find a problem in a collector, you can run its plugin as the user `netdata`:

```bash
cd /var/lib/netdata-manager/store/current/usr/libexec/netdata/plugins.d
sudo -u netdata ./go.d.plugin -d -m MODULE_NAME
```

A plugin that you start in this way does not get its privileges. Thus a collector that needs them can fail here, and work in the
service.

## See the state

```bash
nd-manager status
```

Each user can run this command. All other commands need root. The output shows only the lines that apply:

| Line | Meaning |
|:-----|:--------|
| `Active`, `Running` | The active release, and whether its Agent runs |
| `On trial` | The release is new. If it fails, `nd-manager` returns to the release before |
| `Returned` | The last new release failed, and `nd-manager` returned from it |
| `Held back` | `nd-manager` does not install this release again at this time, because this system returned from it |
| `Channel` | `stable` or `nightly` |
| `Components` | The installed [components](#components) |
| `New`, `Declined`, `Fits this system`, `Available` | Components that are not installed |
| `Updates`, `Last look`, `Newest release` | Whether automatic updates are on, and what the last look for a release found |
| `Waiting` | Why `nd-manager` does not install the newest release now, and what you can do |
| `Package` | The version of `nd-manager` |
| `Migration`, `The way back` | The state of an [upgrade from version 2](#upgrade-from-version-2) |
| `Not in use` | Another installation of version 2, which `nd-manager` does not take over |
| `Problem` | What is wrong, and what you can do |

For scripts, use `nd-manager status --json`.

## Updates

`nd-manager` looks for a new release approximately one time each day, and installs it. To do it now:

```bash
sudo nd-manager check     # looks for a release, and installs nothing
sudo nd-manager update    # installs the newest release
```

The Agent restarts during an update. For the first minutes, the new release is on trial. If its Agent stops again and again, or
does not answer, `nd-manager` starts the release before again. It tries the failed release again after a day, then after a week,
then after a month.

`nd-manager` does not update itself. Your package manager, the daily job of Netdata or the
[kickstart script](/packaging/installer/UPDATE.md) does that. If a release needs a newer `nd-manager`, the line `Waiting` tells
you to update the package.

### New major versions

A new major version can change how things work, so `nd-manager` does not install it by itself. Read its release notes, then run:

```bash
sudo nd-manager update --accept-major
```

### When updates are installed

| Setting in `/etc/netdata-manager/config.yaml` | Effect |
|:------------------------------------|:-------|
| `updates: true` | `nd-manager` installs each new release. This is the default |
| `updates: package` | The Agent gets the version of the package `netdata`. If the Agent is already newer, it stays until the package has a newer version. Use this if your package manager or your repository decides about versions |
| `updates: false` | Only the command `nd-manager update` installs a release |
| `window` | `nd-manager` looks for releases and installs them only on these days, and in these hours |

With `updates: package`, `nd-manager` also installs a new major version, if it is the version of the package.

### Channels

The channel is `stable` or `nightly`. The default is the channel of the installed package. To change it, set `channel` in
`/etc/netdata-manager/config.yaml`, then run `sudo nd-manager update`.

`nd-manager` never installs an older version as an update. After a change from `nightly` to `stable`, the active nightly release
stays until there is a stable release that is newer. Until then, `nd-manager update` ends with exit code 3, and `Last look` shows the
reason. This is normal. To go to the stable release now, run `sudo nd-manager rollback VERSION`.

## Components

A release has these components. The component `netdata` is the Agent, and is always installed.

| Component | What it does | Installed by default |
|:----------|:-------------|:---------------------|
| `dashboard` | The local dashboard | Yes |
| `apps` | Metrics of applications, users and groups | Yes |
| `go` | Collectors for databases, web servers, containers, network devices and other applications | Yes |
| `debugfs` | Kernel metrics, hardware sensors and power usage | Yes |
| `slabinfo`, `perf` | Kernel slab metrics, and processor counters. `netdata.conf` must turn them on | Yes |
| `nfacct` | Netfilter accounting and connection tracking | Yes |
| `ebpf`, `ebpf-code-legacy` | Kernel metrics with eBPF (only x86_64) | Yes |
| `network-viewer` | The network connections of processes and containers | Yes |
| `scripts` | Nagios plugins and your scripts as collectors | Yes |
| `otel`, `otelcol` | OpenTelemetry metrics, logs and traces, and the OpenTelemetry Collector | Yes |
| `dem` | Digital experience monitoring | Yes |
| `wmi` | Metrics of Windows systems over WMI | Yes |
| `ha` | Collection jobs that several Agents share | Yes |
| `systemd-journal` | The logs of the systemd journal | If the system has a journal |
| `pythond` | Collectors written in Python | If the system has `python3` |
| `chartsd` | Collectors for Libreswan and OpenSIPS | If the system has `ipsec` or `opensipsctl` |
| `ipmi` | Hardware sensors over IPMI | If the system has an IPMI device |
| `netflow` | NetFlow, IPFIX and sFlow | No |
| `ip-intel-data` | Networks and countries of IP addresses | With `netflow` and `dem`, which need it |
| `ibm` | Collectors for IBM i, Db2, MQ and WebSphere (only x86_64). See [the component `ibm`](#the-component-ibm) | No |

`nd-manager` looks at the system only for the first installation. Later updates keep your components. To change them:

```bash
sudo nd-manager add netflow
sudo nd-manager remove wmi dem
```

### New components

An update never installs a component that you did not have. If a new release has a new component, `nd-manager status` shows it in the
line `New`. To approve it, run `sudo nd-manager add NAME`.

### The component `ibm`

All other components have the libraries that they need. This one uses two parts of the system:

- glibc 2.28 or later. Thus it does not work on Alpine Linux and other systems with a different C library.
- unixODBC. Install the package `unixodbc` on Debian and Ubuntu, or `unixODBC` on other distributions. IBM i and Db2 also need an ODBC
  driver.

```bash
sudo apt-get install unixodbc    # or: sudo dnf install unixODBC
sudo nd-manager add ibm
```

If the collectors cannot start, `nd-manager add` tells you why, and `nd-manager status` shows it in the line `Problem`. All other
parts of Netdata continue to work. If you install unixODBC later, restart the service: `sudo systemctl restart netdata`. To remove the
component, run `sudo nd-manager remove ibm`.

After an upgrade from version 2, `dnf autoremove` can remove unixODBC, because no package needs it now. To prevent this, run
`sudo dnf mark install unixODBC`.

The component contains the MQ client of IBM. Its licenses are in the directory `usr/lib/netdata/ibm-mqclient/licenses` of the release.

### A fixed list

If a configuration management system decides about components, write the list into `/etc/netdata-manager/config.yaml`:

```yaml
components:
  - apps
  - debugfs
  - go
```

Then run `sudo nd-manager update`. `nd-manager` installs exactly these components, and those that they need. It removes all others.
With such a list, `nd-manager add` and `nd-manager remove` refuse to work: change the list.

## Return to an earlier release

```bash
sudo nd-manager rollback            # the release that was active before
sudo nd-manager rollback v3.1.2     # this version. The letter v is necessary
```

`nd-manager` keeps the active release and the one before. The release before comes back with the components that it had. `nd-manager`
downloads other versions, with the components that you have now.

After a rollback, automatic updates wait for a release that is newer than the one that you left. To install that one again, run
`sudo nd-manager update --accept-held`.

**The limit:** a newer Agent can change the format of its databases. Each release tells the oldest version that can still read
them, and `nd-manager` refuses to go below that version. `nd-manager` cannot return to version 2.

## Find and repair changed files

```bash
sudo nd-manager verify    # compares the files of the active release with the signed release
sudo nd-manager repair    # brings changed files back, and repairs a damaged installation
```

`repair` can download files again. After it, restart the service if it tells you to: `sudo systemctl restart netdata`.

## Systems without a network

`nd-manager` can take a release from a file. It verifies the signature of the file in the same way.

1. On a system with a network,
   [prepare a directory](/packaging/installer/methods/offline.md) with the kickstart script. The directory has the file
   `netdata-release-ARCH-VERSION.tar`, which contains the Agent and all components.
2. Copy the directory to the system without a network, and run its `install.sh`.

If `nd-manager` is installed already, the file of the release is sufficient:

```bash
sudo nd-manager update --from netdata-release-x86_64-v3.1.2.tar
```

`rollback VERSION`, `add`, `remove` and `repair` also accept `--from`. On these systems, set `updates: false`, so that `nd-manager`
does not look for releases.

## Settings

The settings are in `/etc/netdata-manager/config.yaml`. The file must belong to root, and other users must not be able to write to
it. `nd-manager` refuses a file with an unknown setting. A change has effect from the next look for a release, or when you run
`nd-manager update`. For `user`, restart the service.

| Setting | Default | Effect |
|:--------|:--------|:-------|
| `channel` | The channel of the package | `stable` or `nightly`. Has no effect with `updates: package` |
| `updates` | `true` | `true`, `false` or `package`: see [When updates are installed](#when-updates-are-installed) |
| `components` | Not set | The [fixed list](#a-fixed-list) of components |
| `user` | `netdata` | The user of the Agent and its plugins. The setting `run as user` in `netdata.conf` has no effect |
| `window.days` | Each day | A list of `sun`, `mon`, `tue`, `wed`, `thu`, `fri`, `sat` |
| `window.hours` | All hours | Full hours in local time, for example `2-5`. `22-4` ends on the next day |
| `download.sources` | The registry of Netdata | A list of registries, in the order in which `nd-manager` tries them. Each one has a `repository`. `plain_http: true` uses HTTP without encryption. `token_service` is the host that gives the tokens, if it is a different host |
| `download.credentials_file` | Not set | A file with logins for registries and the proxy, in the format of `docker login`. Only root must be able to read it |
| `download.proxy` | Not set | For example `http://proxy.example.com:3128`. `nd-manager` does not use the variable `https_proxy` |
| `download.no_proxy` | Empty | A list of hosts and networks that `nd-manager` connects to without the proxy |
| `download.ca_file` | Not set | A PEM file with more certificate authorities |
| `download.system_ca` | `true` | Whether to trust the certificate authorities of the system |
| `download.connect_timeout` | `20` | Seconds |
| `download.stall_timeout` | `30` | Seconds without data before a download is stopped |
| `download.total_timeout` | `3600` | Seconds for one update. The next try continues with the files that are complete |

An example with a window, and a mirror in your network:

```yaml
updates: true
window:
  days: [sat, sun]
  hours: 2-5
download:
  sources:
    - repository: registry.example.com/mirror/netdata-agent
  ca_file: /etc/ssl/certs/example-ca.pem
```

A mirror must have an exact copy of the releases and their signatures. `nd-manager` accepts only releases that Netdata signed.

## Upgrade from version 2

Your configuration, the identity of the node, the connection to Netdata Cloud and the metrics stay. This is what occurs:

1. You install version 3, or your package manager does. The package `netdata` replaces all earlier packages of Netdata, also a
   static installation in `/opt/netdata` that is in use.
2. With systemd, the Agent of version 2 continues to run. On other systems, it can stop at this time. `nd-manager` downloads a release with the same components as before.
3. `nd-manager` changes the settings that would stop the new Agent, and starts the new Agent.

To see how that goes, run `nd-manager status` or `journalctl -u netdata-migrate`. The journal shows each change that `nd-manager` made:

- If automatic updates were off, it sets `updates: package`. If the Agent had a different user, it sets `user`.
- In `netdata.conf`, it makes the old default directories comments. The copy `netdata.conf.before-nd-manager` has the
  original text.
- It names your other files that have old paths. Correct these files.
- It gives the group of the Agent read access to `netdata.conf` and `stream.conf`, if only root could read them.
- It copies the files of a static installation to the [new paths](#paths-that-changed). This needs free space for a second copy of the
  metrics, and the Agent stops for the last part of the copy. It does not delete `/opt/netdata`, but the
  programs there have no privileges after that. When all is correct, you can delete this directory. If you installed the
  browser runtime of DEM, [run its host helper](/packaging/installer/DEM-RUNTIME.md) first.

If the new Agent does not start, `nd-manager status` shows in the line `The way back` how to return to version 2. For packages of
Netdata, this is a command.
After a complete upgrade, `nd-manager` cannot return to version 2. If you possibly need version 2 again, make a
[backup](/docs/netdata-agent/backup-and-restore-an-agent.md) before the upgrade.

These parts of version 2 are not in the releases of version 3:

| Part | What to use |
|:-----|:------------|
| `freeipmi.plugin` | The component `ipmi`. The upgrade selects it for you |
| `cups.plugin` | The collector [`cups`](/src/go/plugin/go.d/collector/cups/integrations/cups_go_collector.md) of the component `go`. It has the same charts, and finds the CUPS server without configuration. The upgrade selects the component for you. The options in `netdata.conf` have no effect on it: if you had `cups = no` in the section `[plugins]`, set `cups: no` in the section `modules` of `go.d.conf`. The interval is 10 seconds, not 1. To change it, set `update_every` in `go.d/cups.conf`. If you installed `cups.plugin` yourself, it continues to monitor the CUPS server, and the collector does not start |
| `systemd-units.plugin` | `go.d.plugin` has its function `systemd-list-units`. The upgrade selects the component `go` for you. `systemd-units = no` in `netdata.conf` has no effect on it. To switch the function off, set `go.d = no` in the section `[plugins]`. This also stops all collectors of `go.d.plugin`. If you switch off all modules of `go.d.plugin`, it continues to run for this function on systems with systemd |
| `xenstat.plugin` | There is no replacement. If you need it, stay on version 2, or [build the Agent from source](/packaging/installer/methods/manual.md) |

## Scripts and configuration management

These points can need a change in your scripts, playbooks and images:

| Up to version 2 | From version 3 on |
|:----------------|:------------------|
| The package `netdata` has the Agent, and its version is that of the Agent | The package has `nd-manager`. The Agent can have a newer version. If they must be the same, set `updates: package` before the first start |
| Packages with the names `netdata-plugin-*`, `netdata-ebpf-*`, `netdata-dashboard`, `netdata-ip-intel-data` and `netdata-user` | They end. The package `netdata` replaces them, and to install one of them has no effect. Use [components](#components) |
| The package `netdata-dem-runtime` | It is empty, and you can remove it. DEM keeps an installed browser runtime up to date itself. See [the browser runtime](/packaging/installer/DEM-RUNTIME.md) |
| `setcap`, `chown` or `chmod 4750` for a plugin | Remove these steps. `nd-manager` gives the privileges |
| Paths of plugins and stock configuration | See [the new paths](#paths-that-changed) |
| After the installation, the Agent is there | The package manager does not wait for the download. The kickstart script waits. To test it, use `sudo netdatacli ping`, or `running.answers` in `nd-manager status --json` |
| Variables in the section `[environment variables]` of `netdata.conf` | Plugins with privileges do not get them. With systemd, use `sudo systemctl edit netdata`, with `Environment=` in the section `[Service]`. These variables reach the Agent, `go.d.plugin`, `wmi.plugin`, `ipmi.plugin` and the OpenTelemetry Collector |
| `run as user` in `netdata.conf` | `user` in `/etc/netdata-manager/config.yaml` |

These things do not change: the name of the service `netdata`, the commands to start and stop it, `/etc/netdata`, the port, and
the log (`journalctl --namespace=netdata`).

`nd-manager` can run again and again with the same result. It has these exit codes:

| Code | Meaning |
|:-----|:--------|
| 0 | Done, or there was nothing to do |
| 1 | It failed, or `verify` found changes |
| 2 | The command line is wrong |
| 3 | A rule forbids it. The message tells you which one, and what to do |
| 4 | The new release failed, and the release before is active again |
| 5 | The new release is active, but its Agent does not answer at this time |
| 6 | Another process changes the installation. Try again later |

## If something fails

First run `nd-manager status`. The lines `Problem` and `Waiting` usually tell you what to do. For more, read the log:
`journalctl -u netdata --namespace=netdata`. On systems without systemd, the log is `/var/log/netdata-manager.log`.

| Problem | What to do |
|:--------|:-----------|
| There is no Agent after the installation | The download can need some minutes, and `nd-manager` tries again by itself. If `Problem` or `Last look` shows an error of the network, set `download.proxy`, or use [a file](#systems-without-a-network) |
| `nd-manager` refuses a new release (exit code 3) | It is a new major version, or it is older than the active release, or this system returned from it, or it needs a newer package. The message shows the command |
| The new Agent fails, and `nd-manager` returns to the release before | Nothing is necessary for the Agent to run. `Returned` shows the reason |
| The new Agent works incorrectly, but it does not stop | Run `sudo nd-manager rollback` |
| The Agent cannot read `netdata.conf` or `stream.conf` | The status shows the file. Give the group of the Agent read access, then restart the service |
| A collector has no data, and it needs privileges | Look at the log for a capability that the system does not give. In containers and with your own service files, the limit is often there |
| Files of the release are damaged or changed | Run `sudo nd-manager repair` |
