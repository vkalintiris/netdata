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

The package `netdata-dem-runtime`, the browser for tests of websites, is for exactly one version of the Agent. The upgrade
removes it. If you use such tests, install the runtime that DEM keeps up to date itself:

```sh
/var/lib/netdata-manager/store/current/usr/libexec/netdata/netdata-dem-runtime.sh install --agent /usr/sbin/netdata --allow-download
```

On systems with RPM packages, the scripts of `netdata-dem-runtime` 2.13 and earlier stop the Agent during the upgrade. It runs again
when `nd-manager` has downloaded the new release.

## Upgrade from a static installation

The package also replaces a static installation in `/opt/netdata`. `nd-manager migrate` then copies its configuration,
metrics, and identity to `/etc/netdata`, `/var/lib/netdata`, `/var/cache/netdata`, and `/var/log/netdata`.

1. The package keeps the unit of the static installation as `/etc/systemd/system/netdata.service`. Thus the static Agent
   continues to run, also after a crash or a restart of the system.
2. `nd-manager migrate` installs a release. While the static Agent runs, it copies the files that nobody changed for an
   hour.
3. It stops the static Agent, and copies the other files. Then it removes the kept unit, and starts the new Agent.
4. If a step fails, or if the new service does not start, the static Agent starts again, also after a loss of power. This
   is not possible any more after an Agent has started with the copy. The next try is an hour later, and
   after that one a day later, because the host has no Agent during each try. `nd-manager migrate` tries immediately.
5. After completion, `nd-manager migrate` does not delete `/opt/netdata`. But it removes the setuid bits, setgid bits, and
   file capabilities of the programs there, because these programs do not get updates. If your configuration has paths in
   `/opt/netdata`, or if a directory of the new installation is a link into it, the journal tells you this. Look at these
   paths before you delete `/opt/netdata`.

Metrics, logs, and state files that belong to root and have more than one name are not copied. They can be private files
from another directory. For the same reason, the migration refuses to start in these two cases:

- The identity of the Agent belongs to root and has more than one name.
- A private `netdata.conf` or `stream.conf` has more than one name, and users other than root can change its directory.

The static Agent then continues to run, and `nd-manager status` tells you what to do.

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

Only the start of the service can do this, because the sandbox of the service does not let it change files in `/etc` later.
If you replace one of these files, restart the service. Otherwise, the service restarts itself the next time that it must
start the Agent.

## Directories that the Agent cannot write

Before each start, `nd-manager` also makes sure that the user of the Agent can write in `/var/lib/netdata`,
`/var/cache/netdata`, and `/var/log/netdata`. If one of them belongs to root, to `netdata`, or to a user whose directory the
Agent cannot write, the user of the Agent becomes its owner. The files of the earlier owner in it go along.

The user of the Agent also becomes the owner of the files in these directories, for example after you restore a backup as
root, or a backup from another system. In `/var/cache/netdata`, this applies to all files. In `/var/lib/netdata` and
`/var/log/netdata`, it applies to the files directly there and in `registry` and `cloud.d`, but not to other
subdirectories. There, `nd-manager migrate` does it once for the files of root.

If `cache`, `lib`, or `log` in `netdata.conf` names another directory, the same applies to that directory. But if users
other than root can change `netdata.conf` or a directory above it, `nd-manager` does not use these settings.

Links, files with more than one name, and other mounted file systems do not change. `nd-manager` follows a link to such a
directory only if no user other than root can change the link. A group of the Agent must not be able to write in the
directory above.

## Kickstart

`packaging/installer/kickstart.sh` installs versions with `nd-manager` and earlier versions. It selects the steps for
`nd-manager` when `/usr/sbin/nd-manager` exists, and does not compare version numbers.

- With `--no-updates`, it writes `updates: package` to `/etc/netdata-manager/config.yaml` before the installation, because
  `nd-manager` starts its first download immediately. It does not change a file that exists.
- After the installation, it starts the service if an RPM was installed. Then it waits until the Agent answers. It waits
  10 minutes at most, or 30 minutes while a download continues.
- If there is no Agent after that time, or if the service does not run, kickstart shows `nd-manager status` and ends with
  an error. `nd-manager` continues to try.
- If no service manager runs, for example in the build of an image, it shows a warning and ends without an error.
- On a system that has `nd-manager`, it updates the package or the archive. Then it runs `nd-manager update`. If you stopped
  the service, the service stays stopped.
- `--prepare-offline-install-source DIRECTORY` also downloads `netdata-release-ARCH-VERSION.tar`, which contains the Agent.
  `--offline-install-source DIRECTORY` compares both files with the list in the directory before it changes the system.
  Then it installs the archive, and runs `nd-manager update --from` with the release. `nd-manager` verifies the signature
  of the release. On a system that has the package, kickstart installs only the release.
- It does not install an earlier version from an archive on top of `nd-manager`. Use `--reinstall-clean` for that. This
  option deletes the metrics. The package manager decides if it can install an earlier package.
- If the installation of the archive fails, it stops. It does not build the Agent from source on top of `nd-manager`.

`kickstart.sh --uninstall` removes the software, the settings, the metrics, and the logs. The package and the archive have
the uninstaller in `/usr/libexec/netdata/netdata-uninstaller.sh`.

## Removal

| Action | Deleted | Kept |
|:-------|:--------|:-----|
| Remove (DEB, RPM) | The downloaded releases in `/var/lib/netdata-manager`, the daily job | Metrics and identity of the Agent, logs, `/etc/netdata` |
| Purge (DEB) | Also `/var/lib/netdata`, `/var/cache/netdata`, `/etc/netdata-manager` | Logs, and the files in `/etc/netdata` that you made |
| `kickstart.sh --uninstall` | All of the above, the logs, and `/etc/netdata` | With `--interactive`, the directories that you want to keep |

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
