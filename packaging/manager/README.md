# The package `netdata`

This directory builds the native package `netdata`, as DEB and as RPM. The package has `nd-manager`, which downloads
signed releases of the Netdata Agent, runs them, and keeps them up to date. The Agent itself is not in the package.

One package serves all distributions of one processor, because `nd-manager` is static. Systems without a package use the
archive: see [archive/README.md](archive/README.md).

## Build

```sh
# nd-manager, with the version that it reports. Needs Docker, and the crates in the cache of cargo.
packaging/manager/make-programs.sh /tmp/programs v3.0.0

# The packages, in /tmp/packages/deb and /tmp/packages/rpm, and the archive in /tmp/packages/archive.
packaging/manager/make-packages.sh /tmp/programs v3.0.0 /tmp/packages
```

The second step also makes empty DEBs with the names of the earlier packages. `apt upgrade` never removes a package, so
without them it would keep the old Agent.

## Files

| File | Purpose |
|:-----|:--------|
| `CMakeLists.txt` | What is in the packages, and their relations to the earlier ones |
| `tmpfiles.conf` | The directory in `/run`. `nd-manager` makes the others for the user that its configuration names |
| `common.sh` | The part that the scripts of the packages and the archive share |
| `deb/`, `rpm/` | The scripts of the packages |
| `archive/` | The installer of the archive, and the service files for systems without systemd |
| `netdata-migrate.service` | Runs `nd-manager migrate` after an upgrade from the earlier packages |
| `netdata-updater.sh.in` | The daily job that updates `nd-manager`, with `update-packages.sh` or `archive/update.sh` in it |
| `netdata.sh` | The command `netdata` |
| `tests/` | See below |

## Upgrade from the earlier packages

1. Before the old files go, the package writes the names of the old packages to `/var/lib/netdata-manager/before`.
2. The old Agent continues to run. A file in `/run` prevents a restart, because its program is gone.
3. The package starts `netdata-migrate.service`, and does not wait for it.
4. `nd-manager migrate` installs a release that has the same components, starts it, and deletes both files. It also
   changes the settings that prevent the start of the new Agent. The journal tells each change:
   `journalctl -u netdata-migrate`.

`nd-manager migrate` continues after an interruption, also after a restart of the system. `nd-manager status` shows its
state.

If a host has the earlier packages and a static installation, the package takes over the one that runs. The journal and
`nd-manager status` name both.

If the new Agent does not start or does not answer, `nd-manager status` shows the command that installs the earlier
packages again.

## Upgrade from a static installation

The package also replaces a static installation in `/opt/netdata`. `nd-manager migrate` then copies its configuration,
metrics, and identity to `/etc/netdata`, `/var/lib/netdata`, `/var/cache/netdata`, and `/var/log/netdata`.

1. The package keeps the unit of the static installation as `/etc/systemd/system/netdata.service`. Thus the static Agent
   continues to run, also after a crash or a restart of the system.
2. `nd-manager migrate` installs a release. While the static Agent runs, it copies the files that nobody changed for an
   hour.
3. It stops the static Agent, and copies the other files. Then it removes the kept unit, and starts the new Agent.
4. If a step fails, or if the new service does not start, the static Agent starts again. The next try is an hour later, and
   after that one a day later, because the host has no Agent during each try. `nd-manager migrate` tries immediately.
5. After completion, `nd-manager migrate` does not delete `/opt/netdata`. But it removes the setuid bits, setgid bits, and
   file capabilities of the programs there, because these programs do not get updates. If your configuration has paths in
   `/opt/netdata`, the journal tells you to look at them before you delete it.

Files that belong to root and have more than one name are not copied. They can be private files from another directory.

If you remove the package before the copy is complete, the static Agent and its unit in `/etc/systemd/system` stay.
Delete this unit if you update the static installation later, because it has priority over the unit of that update.

## Settings that the Agent cannot read

The Agent is never root. Before each start, `nd-manager` makes sure that the user of the Agent can read `netdata.conf` and
`stream.conf`. If only root or one other user can read them, they get the group of the Agent and a mode such as 0640, and
`/etc/netdata` gets a mode such as 0750. The owner stays the same. The log tells each change.

In these cases, `nd-manager` does not change a file:

- It is a link.
- Another group can read it.
- Users other than root and the owner of the file can change it, or a directory above it.

The Agent then does not start until the user of the Agent can read the file. `nd-manager status` and the log tell you what to do.
During an upgrade, `nd-manager migrate` does the same before it stops the earlier Agent. If it cannot change a file, the
earlier Agent continues to run.

## Directories that the Agent cannot write

Before each start, `nd-manager` also makes sure that the user of the Agent can write in `/var/lib/netdata`,
`/var/cache/netdata`, and `/var/log/netdata`. If one of them belongs to root, to `netdata`, or to a user whose directory the
Agent cannot write, the user of the Agent becomes its owner. The files of the earlier owner in it go along.

The user of the Agent also becomes the owner of the files of root in these directories, for example after you restore a
backup as root. In `/var/cache/netdata`, this applies to all files. In `/var/lib/netdata` and `/var/log/netdata`, it applies
to the files directly there and in `registry` and `cloud.d`, but not to other subdirectories. `nd-manager migrate` does it
once for all files.

Links, files with more than one name, and other mounted file systems do not change. `nd-manager` follows a link to such a
directory only if no user other than root can change the link.

## Removal

| Action | Deleted | Kept |
|:-------|:--------|:-----|
| Remove (DEB, RPM) | The downloaded releases in `/var/lib/netdata-manager`, the daily job | Metrics and identity of the Agent, logs, `/etc/netdata` |
| Purge (DEB) | Also `/var/lib/netdata`, `/var/cache/netdata`, `/etc/netdata-manager` | Logs, and the files in `/etc/netdata` that you made |

## Tests

```sh
# Images with systemd, and with the earlier packages. Needs the network, once.
packaging/manager/tests/prepare-image.sh debian:13 netdata-package-test:debian13

# All cases, or the ones that you name. The second directory has the packages of a newer version.
packaging/manager/tests/run-package.sh /tmp/packages /tmp/newer netdata-package-test:debian13
packaging/manager/tests/run-package.sh /tmp/packages /tmp/newer netdata-package-test:debian13 upgrade remove
```

Without more, only the cases run that need no release. The others need the test binary of `nd-manager`, which makes signed
releases with a key of its own, and packages that start this binary:

```sh
TEST=manager src/crates/nd-manager/tests/static-test-binary.sh /tmp/test    # shows the path of the binary
packaging/manager/tests/test-programs.sh /tmp/test-programs v3.0.0
packaging/manager/make-packages.sh /tmp/test-programs v3.0.0 /tmp/test-packages
# The same with v3.0.1 for the second directory.
MANAGER=/tmp/test/.../manager packaging/manager/tests/run-package.sh /tmp/test-packages /tmp/test-newer \
  netdata-package-test:debian13
```
