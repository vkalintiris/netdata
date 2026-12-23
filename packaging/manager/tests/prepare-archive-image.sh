#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Makes the images of run-archive.sh that prepare-image.sh does not make: other service managers than systemd, and Arch.
#
# usage: prepare-archive-image.sh BASE TAG
#   BASE  alpine:3 (OpenRC), archlinux (systemd), ghcr.io/void-linux/void-glibc-full (runit) or chimeralinux/chimera (dinit)
#
# PACKAGES names a directory with what the image lacks. Then no network is needed. For Alpine, these are the packages of
# 'openrc bash curl procps-ng busybox-openrc logrotate' and all that they need. For Void, static programs 'bash' and 'curl',
# such as those in /opt/netdata/bin of a static installation, which are needed in any case. For Chimera, the same and
# 'busybox.static' of Alpine, and the package 'dinit'.

set -euo pipefail

usage="usage: prepare-archive-image.sh BASE TAG"
base=${1:?${usage}}
tag=${2:?${usage}}
container="netdata-archive-image-$$"
trap 'docker rm -f "${container}" >/dev/null 2>&1 || true' EXIT
trap 'exit 1' INT TERM

options=()
[ -z "${PACKAGES:-}" ] || options=(--network=none -v "$(realpath "${PACKAGES}"):/packages:ro")

docker run --name "${container}" --memory=1g --pids-limit=500 "${options[@]}" "${base}" sh -euc '
  mkdir -p /etc/cron.daily
  . /etc/os-release
  case "${ID}" in
    alpine)
      rmdir /etc/cron.daily
      if [ -d /packages ]; then
        apk add --no-network --allow-untrusted /packages/*.apk
      else
        apk add --no-cache openrc bash curl procps-ng busybox-openrc logrotate
      fi
      # The consoles of a container do not exist.
      sed -i /tty/d /etc/inittab
      sed -i "s/^#rc_sys=.*/rc_sys=docker/" /etc/rc.conf
      rc-update add crond default
      ;;
    arch)
      systemctl mask console-getty.service getty@.service serial-getty@.service systemd-udevd.service systemd-firstboot.service
      ;;
    void)
      cp /packages/bash /packages/curl /usr/local/bin/
      ln -s /usr/local/bin/bash /usr/bin/bash
      # They want to mount file systems and to open consoles.
      rm -f /etc/runit/core-services/* /etc/runit/runsvdir/default/*
      ;;
    chimera)
      apk add --no-network --allow-untrusted --force-non-repository /packages/dinit*.apk
      cp /packages/bash /packages/curl /packages/busybox.static /usr/bin/
      for name in tar pgrep pkill ps setpriv mount umount; do ln -s busybox.static "/usr/bin/${name}"; done
      # Those of the distribution need a whole system.
      mkdir -p /etc/dinit.d/boot.d
      for name in early-fs-local.target network.target; do echo "type = internal" > "/etc/dinit.d/${name}"; done
      printf "type = internal\nwaits-for.d = boot.d\n" > /etc/dinit.d/boot
      ;;
  esac
  ' &
# In the background, so a signal runs the trap at once.
wait $!
case "${base}" in
  *alpine*) command=/sbin/init stop=SIGTERM ;;
  *chimera*) command=/usr/bin/dinit stop=SIGTERM ;;
  *void*) command=/usr/bin/runit-init stop=SIGCONT ;;
  *) command=/usr/lib/systemd/systemd stop=SIGRTMIN+3 ;;
esac
docker commit -c "CMD [\"${command}\"]" -c "STOPSIGNAL ${stop}" "${container}" "${tag}" > /dev/null
echo "${tag}"
