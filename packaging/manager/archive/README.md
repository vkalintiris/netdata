# The archive for systems without a package

Some Linux systems have no `netdata` package of ours. For them, `make-packages.sh` also builds
`archive/netdata-ARCH-VERSION.gz.run`. This file installs `nd-manager` in the same places as the package.

The file replaces the static installer. It has the same name and accepts the same options. Thus the updater of a static
installation, `kickstart.sh`, and mirrors can use it without a change.

## Install

Run the file as root. Options come after `--`.

```sh
sh netdata-x86_64-v3.0.0.gz.run --accept
sh netdata-x86_64-v3.0.0.gz.run --accept -- --disable-telemetry
```

| Option | Effect |
|:-------|:-------|
| `--dont-start-it` | The service does not start or restart. An Agent that runs continues to run |
| `--disable-telemetry` | The Agent sends no anonymous statistics |
| `--remove` | Removes `nd-manager`: see below |

These options of the static installer have no effect: `--auto-update`, `--stable-channel`, `--nightly-channel`,
`--preview-channel`, `--certificates`, `--certificate-test-url`. `nd-manager` uses the channel of its own version.

If an installation or a removal stops before its end, run it again.

## Update

`nd-manager` updates the Agent, but not itself. To update `nd-manager`, run a newer file, or turn on the daily update:

```sh
/usr/libexec/netdata/netdata-updater.sh --enable-auto-updates
```

The daily update needs `curl` or `wget`. It downloads these files from `https://artifacts.netdata.cloud/CHANNEL/latest`:

1. `Manifest`, the list of the files with their sizes and checksums, and its signature `Manifest.sig`. The installed
   `nd-manager` verifies the signature.
2. `Version`. If the installed version is the same or newer, the update stops here.
3. The archive for the processor of this system.

`CHANNEL` is the `channel` in `/etc/netdata-manager/config.yaml`. Without this setting, it is the channel of the installed
version. If a file is not as the list says, the update installs nothing. A system with the `stable` channel does not install a
nightly version, also if the list has one. If you stopped the service, the update does not start it. This is also true if the
update was interrupted and runs again.

These settings are in `/etc/netdata/netdata-updater.conf`. The update ignores this file if users other than root can change
it or its directory.

| Setting | Effect |
|:--------|:-------|
| `NETDATA_ACCEPT_MAJOR_VERSIONS` | The new major versions that the daily update can install, for example `'4'`. Without it, a new major version is not installed |
| `NETDATA_ARTIFACT_URL_PREFIX` | The address of a mirror that has these files, for example `https://mirror.example.com/netdata` |
| `NETDATA_UPDATER_JITTER` | The longest random delay before the update, in seconds. The default is 3600 |

## When the file refuses to install

In these cases, the file installs nothing and ends with exit code 3:

- A package `netdata` is installed (DEB, RPM, `pacman` or `apk`).
- Root cannot write to a directory that it needs, such as `/usr/sbin`. Use the container image on these systems.
- The installed version is newer.
- The file is for a different processor, or `nd-manager` cannot run on this system.
- A user other than root can change one of the directories, or a directory above it. For `/etc/netdata`, the file corrects
  the owner and the mode.

All other errors end with exit code 1.

## The service

| Service manager | Service file |
|:----------------|:-------------|
| systemd | The units of the package, in `/usr/lib/systemd/system` |
| OpenRC | `/etc/init.d/netdata`. For the Agent, `/etc/conf.d/netdata` can set `NETDATA_EXTRA_ARGS` |
| runit | `/etc/sv/netdata/run` |
| dinit | `/etc/dinit.d/netdata` |
| Init scripts | `/etc/init.d/netdata`. For the Agent, `/etc/default/netdata` can set `EXTRA_OPTS` |
| None | `/usr/share/netdata-manager/init.d`. Run it with `start` each time the system starts |

Without systemd, the log is `/var/log/netdata-manager.log`.

## Static installations

The file takes over a static installation in `/opt/netdata`, as the package does. The static Agent continues to run until
`nd-manager` has downloaded a release. If it had no service, `nd-manager` starts with the system from now on. With runit and dinit it restarts once before that.
With systemd, `netdata-migrate.service` does this work. Without systemd, the service does it.

An Agent that you built from source is not taken over. Without systemd, the file stops it, and `nd-manager` starts the new
Agent when it has downloaded a release.

If you remove `nd-manager` before this is complete, the static Agent and its service file come back.
If the static Agent had no service, it stops, and the output shows the command that starts it.

## Remove

```sh
sh /usr/share/netdata-manager/install.sh --remove
```

This deletes the files of the archive, the downloaded releases, and the daily job. It does not delete the metrics, the
identity and the logs of the Agent, `/etc/netdata-manager`, or the files in `/etc/netdata` that you made.

## Tests

```sh
# An image with OpenRC. The script lists the others. The images of prepare-image.sh are for systemd.
packaging/manager/tests/prepare-archive-image.sh alpine:3 netdata-archive-test:alpine

# MANAGER, and both directories, are as for run-package.sh with the test binary.
MANAGER=/tmp/test/.../manager packaging/manager/tests/run-archive.sh /tmp/test-packages /tmp/test-newer \
  netdata-archive-test:alpine
```
