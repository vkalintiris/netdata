#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# The entry point of the image: prepares the container, and starts nd-manager with the release of the image.

set -e

release=/opt/netdata-release
user=${DOCKER_USR:-netdata}

# The kernel drops signals for process 1 that nobody handles, and 'docker stop' would wait until it kills the container.
trap 'kill $(jobs -p) 2> /dev/null; exit 143' TERM INT QUIT

# Runs a command that can take long. The shell handles a signal only while it waits for a job.
patiently() {
  "$@" &
  wait $!
}

warn() {
  echo >&2 "WARNING: $*"
}

# Adds the user of the Agent to the group with this number, and makes the group if there is none.
add_user_to_gid() { # GID NAME
  if ! getent group "$1" > /dev/null; then
    echo "Creating the group $2 with GID $1"
    addgroup --gid "$1" "$2" || return 1
  fi
  if ! id -G "${user}" | tr ' ' '\n' | grep -qx "$1"; then
    echo "Adding the user ${user} to the group with GID $1"
    usermod --append --groups "$1" "${user}" || return 1
  fi
}

# The number of the group that a file belongs to, or nothing.
group_of() {
  stat -L -c %g "$1" 2> /dev/null || true
}

# Runs a command that writes to /etc/netdata. If others than root can change this directory, they can put links there, maybe
# at this moment. So the command then runs as one of them, and can only do what they can do themselves.
in_etc() {
  local uid gid others
  read -r uid gid others < <(stat -c '%u %g %A' /etc/netdata)
  if [ "${EUID}" -ne 0 ] || { [ "${uid}" -eq 0 ] && [[ ${others} != ?????w* && ${others} != ????????w* ]]; }; then
    "$@"
    return
  fi
  [ "${uid}" -ne 0 ] || uid=$(id -u "${user}") || return 1
  setpriv --reuid "${uid}" --regid "${gid}" --clear-groups "$@"
}

if [ ! -w / ] && [ "${EUID}" -eq 0 ]; then
  warn "This Docker host appears to not properly support newer stat system calls. This is known to cause issues with Netdata (most notably, nodes running on such hosts **cannot be claimed**)."
  warn "For more information, see https://learn.netdata.cloud/docs/agent/claim#known-issues-on-older-hosts-with-seccomp-enabled"
fi

if [ "${DISABLE_TELEMETRY:-0}" != "0" ] || [ "${DO_NOT_TRACK:-0}" != "0" ]; then
  # The Agent reads this one too. The file does not work if /etc/netdata is read-only, or belongs to another user.
  export DISABLE_TELEMETRY=1
  in_etc touch /etc/netdata/.opt-out-from-anonymous-statistics 2> /dev/null || true
fi

if [ "${EUID}" -eq 0 ]; then
  chmod o+rX / 2> /dev/null || echo "Unable to change permissions without errors."

  if [ "$(id -u "${user}" 2> /dev/null)" = 0 ]; then
    warn "DOCKER_USR is '${user}', but the Agent does not run as root any more. It runs as 'netdata'."
    user=netdata
  fi

  if [ -n "${NETDATA_EXTRA_APK_PACKAGES}" ]; then
    warn "Netdata’s Docker images have switched from Alpine to Debian as a base platform. Supplementary package support is now handled through the NETDATA_EXTRA_DEB_PACKAGES variable instead of NETDATA_EXTRA_APK_PACKAGES."
    warn "The container will still run, but supplementary packages listed in NETDATA_EXTRA_APK_PACKAGES will not be installed."
    warn "To remove these messages, either undefine NETDATA_EXTRA_APK_PACKAGES, or define it to an empty string."
  fi

  if [ -n "${NETDATA_EXTRA_DEB_PACKAGES}" ]; then
    echo "Fetching APT repository metadata."
    if ! patiently apt-get update; then
      echo "Failed to fetch APT repository metadata."
    else
      echo "Installing supplementary packages."
      # shellcheck disable=SC2086
      if ! DEBIAN_FRONTEND=noninteractive patiently apt-get install -y --no-install-recommends ${NETDATA_EXTRA_DEB_PACKAGES}; then
        echo "Failed to install supplementary packages."
      fi
    fi
  fi

  BALENA_PGID=$(group_of /var/run/balena.sock)
  DOCKER_PGID=$(group_of /var/run/docker.sock)
  if [ -n "${BALENA_PGID}" ]; then
    echo "Netdata detected balena-engine.sock"
    export DOCKER_HOST=unix:///var/run/balena-engine.sock PGID="${BALENA_PGID}"
  elif [ -n "${DOCKER_PGID}" ]; then
    echo "Netdata detected docker.sock"
    export DOCKER_HOST=unix:///var/run/docker.sock PGID="${DOCKER_PGID}"
  fi
  if [ -n "${PGID}" ]; then
    echo "Configuring docker group (GID ${PGID}) for ${user}"
    add_user_to_gid "${PGID}" docker || warn "The user ${user} is not in the group ${PGID}, so Netdata may not reach the Docker socket."
  fi

  # The configuration files of Proxmox VMs and containers
  gid=$(group_of /host/etc/pve)
  [ -z "${gid}" ] || add_user_to_gid "${gid}" proxmox-etc-pve || true

  gid=$(group_of /dev/nvidiactl)
  [ "${gid:-0}" -eq 0 ] || add_user_to_gid "${gid}" nvidia-dev || true

  # Earlier images had plugins that wrote files as root. With another DOCKER_USR, the files of 'netdata' go along.
  patiently nd-manager take-over-files "${user}" netdata || true

  # The Agent opens its log files, which are links to these two, as its own user.
  for fd in 1 2; do
    # Only what the container runtime made for this container, and not a device that others use. Those of this shell: in
    # /proc/self, chown would find its own.
    if [ -p "/proc/$$/fd/${fd}" ] || [ -t "${fd}" ]; then
      chown "${user}" "/proc/$$/fd/${fd}" 2> /dev/null || true
    fi
  done
else
  warn "Entrypoint started as non-root user. This is not officially supported and some features may not be available."
fi

if mountpoint -q /etc/netdata; then
  echo "Copying stock configuration to /etc/netdata"
  # Not the directory itself, because its owner and mode belong to the administrator.
  patiently in_etc cp -an /etc/netdata.stock/* /etc/netdata.stock/.[^.]* /etc/netdata/ || warn "Cannot copy all of the stock configuration to /etc/netdata."
  if [ -w /etc/netdata ]; then
    # Without the old one first, which can belong to root.
    in_etc sh -c 'rm -f "$1" && hostname > "$1"' - /etc/netdata/.container-hostname || true
  fi
elif [ -w /etc/netdata ]; then
  rm -f /etc/netdata/.container-hostname || true
fi

# The Agent looks at the host there only if both are mounted. The plugins get the path from nd-manager, and have to agree.
prefix=/host
previous=
for argument in "$@"; do
  [ "${previous}" != -s ] || prefix=${argument}
  previous=${argument}
done
unset NETDATA_HOST_PREFIX
if [ "$(stat -f -c %T "${prefix}/proc" 2> /dev/null)" = proc ] && [ "$(stat -f -c %T "${prefix}/sys" 2> /dev/null)" = sysfs ]; then
  export NETDATA_HOST_PREFIX=${prefix}
fi

# nd-manager finds a signal that comes before it is ready, if it is blocked until then.
exec env --block-signal=TERM,INT,QUIT nd-manager --release "${release}" --user "${user}" -D -s /host -p "${NETDATA_LISTENER_PORT:-19999}" "$@"
