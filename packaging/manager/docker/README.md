# The Docker image with nd-manager

This directory builds the Docker image of Netdata from a signed release. `nd-manager` starts the Agent and its plugins in the
container. The published image comes from `packaging/docker/`, until this one replaces it.

## Build

You need two things:

- the programs: `packaging/manager/make-programs.sh PROGRAMS VERSION`, with the version of the release
- the release, as an OCI layout: see `packaging/oci/README.md`

Then run:

```sh
packaging/manager/docker/make-image.sh PROGRAMS RELEASE TAG
```

During the build, `nd-manager` checks the signature of the release and the digest of each file. The build stops if something is
wrong, or if the programs, the release and its name in the layout do not have the same version. For a release that is signed with another key, such as in a test, `tests/test-manager.sh` makes an `nd-manager` that
trusts that key.

There are two variants. They have different components, see `regular.yaml` and `dem.yaml`:

| Target | Contents |
|---|---|
| `regular` | The components of the published image, but see below for two that are missing |
| `dem` | Also digital experience monitoring, with its browser |

The target `dem` needs the browser runtime of the same release, in the directory that `packaging/docker/Dockerfile` also uses:

```sh
packaging/manager/docker/make-image.sh PROGRAMS RELEASE TAG dem --build-context dem-inputs=DIR
```

## Differences from the published image

You use the image as described in `packaging/docker/README.md`. These points are different:

- **Users.** Only `nd-manager` runs as root. The Agent and the plugins run as the user `netdata`, and each plugin gets only the
  capabilities that it needs. No file of Netdata has setuid or a capability.
- **`DOCKER_USR=root`** does not work any more. The Agent then runs as `netdata`, and the log has a warning.
- **`--user`** works with each number, if the group is 0 or if this user can write to the volumes. The Agent and all plugins then
  run as this user, without privileges. They see less than with the default user, and some plugins do not start. The log names them.
- **Few capabilities.** With `--cap-drop ALL`, add at least `SETUID` and `SETGID`, or use `--user`. If `KILL` or `SETPCAP` is
  missing, all programs run without privileges, as with `--user`.
- **Settings.** The Agent is never root. If only root, or only one user of the host, can read `netdata.conf` or `stream.conf`,
  `nd-manager` gives the file the group of the Agent, lets this group read it and enter `/etc/netdata`, and writes this to the
  log. The owner stays the same. In some cases it does not do this: the mount is read-only, the file is a link, another group has
  access to it, or users other than its owner can change the directory. The container then stops, and the log tells you what to
  do. With `--user`, there is only a warning.
- **Files in volumes.** Some plugins of earlier images wrote files as root. When the container starts, these files in the state,
  cache and log directories get the user of the Agent as their owner. The same occurs if one of these directories belongs to a
  user of the host and the Agent cannot write there: the directory and the files of that user get the user of the Agent as their
  owner. Links, files with more than one name, and other mounted file systems stay as they are.
- **Updates.** Pull a new image and create the container again. In the image, commands such as `nd-manager update` do nothing.
- **Units of systemd.** A release does not have `systemd-units.plugin`. `go.d.plugin` provides its function `systemd-list-units`.
  It needs the same mount `/run/dbus`. Without this mount, the function is not available. If the host uses `dbus-daemon`, such as
  Debian and Ubuntu, the bus refuses a user ID that the host does not have. The host then needs a user with the ID 201, which is
  that of the Agent in the image. To add one, use `sudo useradd --system --uid 201 --no-create-home netdata-container`.
  Then restart the container.
- **Images made from this one.** Do not change the owner of the plugins, for example with
  `chown -R netdata /usr/libexec/netdata`. `nd-manager` does not start a plugin with privileges if a user other than root can
  change it. The log has an error for each such plugin.
- **`DAC_READ_SEARCH`.** Some plugins read files that only root can read. Docker does not give this capability by default. These
  plugins then get `DAC_OVERRIDE`, which also lets them write to each file in the container. To prevent this, add
  `--cap-add DAC_READ_SEARCH`.
- **`--pids-limit`.** Use 500 or more. Below 200, the Agent does not start reliably.

## Tests

```sh
packaging/manager/docker/tests/run-build.sh PROGRAMS RELEASE OTHER_PROGRAMS
OLD_IMAGE=netdata/netdata:stable packaging/manager/docker/tests/run-image.sh TAG
```

`run-image.sh` takes the names of cases as further arguments. No container of these tests has a network or can load eBPF
programs.
