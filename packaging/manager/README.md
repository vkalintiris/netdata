# The package `netdata`

This directory builds the native package `netdata`, as DEB and as RPM. The package has `nd-manager`, which downloads
signed releases of the Netdata Agent, runs them, and keeps them up to date. The Agent itself is not in the package.

One package serves all distributions of one processor, because `nd-manager` is static.

## Build

```sh
# nd-manager, with the version that it reports. Needs Docker, and the crates in the cache of cargo.
packaging/manager/make-programs.sh /tmp/programs v3.0.0

# The packages, in /tmp/packages/deb and /tmp/packages/rpm.
packaging/manager/make-packages.sh /tmp/programs v3.0.0 /tmp/packages
```

The second step also makes empty DEBs with the names of the earlier packages. `apt upgrade` never removes a package, so
without them it would keep the old Agent.

## Files

| File | Purpose |
|:-----|:--------|
| `CMakeLists.txt` | What is in the packages, and their relations to the earlier ones |
| `common.sh` | The part that the scripts of both formats share |
| `deb/`, `rpm/` | The scripts of the packages, and the init script for Debian without systemd |
| `netdata-migrate.service` | Runs `nd-manager migrate` after an upgrade from the earlier packages |
| `netdata-updater.sh.in` | The daily job that updates this package |
| `netdata.sh` | The command `netdata` |
| `tests/` | See below |

## Upgrade from the earlier packages

1. Before the old files go, the package writes the names of the old packages to `/var/lib/netdata-manager/before`.
2. The old Agent continues to run. A file in `/run` prevents a restart, because its program is gone.
3. The package starts `netdata-migrate.service`, and does not wait for it.
4. `nd-manager migrate` installs a release that has the same components, starts it, and deletes both files.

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

`nd-manager migrate` does not exist yet. In the tests `tests/migrate-stand-in.sh` takes its place.
