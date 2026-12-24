#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs in the container of prepare-image.sh. systemd does not run there, so no Agent starts.

set -euo pipefail

export DEBIAN_FRONTEND=noninteractive DISABLE_TELEMETRY=1
. /etc/os-release

tools() {
  case " ${ID} ${ID_LIKE:-} " in
    *" debian "*)
      site=${ID}/${VERSION_CODENAME}
      apt-get update -qq
      apt-get install -y -qq systemd systemd-sysv dbus cron logrotate curl ca-certificates apt-utils procps \
        unattended-upgrades lsb-base
      # Images of containers forbid the start of services with it.
      rm -f /usr/sbin/policy-rc.d
      ;;
    *" suse "*)
      site=opensuse/${VERSION_ID}/x86_64
      zypper -n install systemd dbus-1 cronie logrotate curl createrepo_c rpm-build procps gawk findutils
      # Without the network they only cost time.
      zypper lr | awk -F'|' 'NF > 3 && $1 + 0 { gsub(/ /, "", $2); print $2 }' > /repositories
      ;;
    *)
      site=el/${VERSION_ID%%.*}/x86_64
      [ "${ID}" != fedora ] || site=fedora/${VERSION_ID}/x86_64
      dnf install -y -q systemd cronie logrotate createrepo_c rpm-build procps-ng findutils diffutils dnf-automatic python3-dnf-plugin-versionlock \
        'dnf-command(download)'
      command -v curl > /dev/null || dnf install -y -q curl
      [ "${ID}" = fedora ] || dnf install -y -q epel-release
      ;;
  esac
  # The consoles of a container do not exist.
  systemctl mask console-getty.service getty@.service serial-getty@.service systemd-udevd.service > /dev/null 2>&1

  mkdir /old
  if [ -d /packages ]; then
    find /packages -maxdepth 1 \( -name '*.deb' -o -name '*.rpm' \) ! -name '*-repo*' -exec cp {} /old/ \;
  else
    url=https://repository.netdata.cloud/repos/stable/${site}
    curl -sfL "${url}/" | grep -o 'href="[^"]*"' | cut -d '"' -f 2 | sed 's,^\./,,' |
      grep -E "^netdata.*[_-]${OLD_VERSION}[+-].*(amd64|x86_64)\.(deb|rpm)$" |
      grep -Ev 'debuginfo|debugsource|dbgsym|plugin-ibm|dem-runtime' |
      while read -r file; do curl -sfL --remote-time -o "/old/${file}" "${url}/${file//+/%2B}"; done
  fi
  # Its content is of no use without the network, but the updater of the earlier packages wants it.
  if command -v dpkg-deb > /dev/null; then
    mkdir -p /tmp/repo/DEBIAN
    printf 'Package: netdata-repo\nVersion: 5\nArchitecture: all\nMaintainer: test\nDescription: test\n' > /tmp/repo/DEBIAN/control
    dpkg-deb -b /tmp/repo /old/netdata-repo_5_all.deb
  else
    printf '%s\n' 'Name: netdata-repo' 'Version: 5' 'Release: 1' 'Summary: test' 'License: GPL' 'BuildArch: noarch' \
      '%description' 'test' '%files' > /tmp/repo.spec
    rpmbuild --quiet -bb --define '_rpmdir /old' --define '_rpmfilename %{NAME}-%{VERSION}.rpm' /tmp/repo.spec
  fi
  ls /old
  if command -v apt-get > /dev/null; then
    (cd /old && apt-ftparchive packages . > Packages)
  else
    createrepo_c -q /old
  fi
}

old() {
  # Nothing installs these by itself, and the upgrade has to find the components that take their place.
  local renamed=(netdata-plugin-cups netdata-plugin-freeipmi)
  # The Agent must not load eBPF programs into the kernel of the host.
  mkdir -p /etc/netdata
  touch /etc/netdata/.opt-out-from-anonymous-statistics
  if command -v apt-get > /dev/null; then
    echo 'deb [trusted=yes] file:/old ./' > /etc/apt/sources.list.d/netdata.list
    apt-get update -qq
    apt-get install -y -q netdata netdata-repo netdata-plugin-netflow "${renamed[@]}"
    apt-get clean
  elif command -v dnf > /dev/null; then
    printf '[netdata]\nname=netdata\nbaseurl=file:///old\ngpgcheck=0\nenabled=1\n' > /etc/yum.repos.d/netdata.repo
    dnf install -y netdata netdata-repo netdata-plugin-netflow "${renamed[@]}"
    dnf clean packages
  else
    zypper -n addrepo --no-gpgcheck --priority 50 file:///old netdata
    zypper -n install netdata netdata-repo netdata-plugin-netflow "${renamed[@]}"
    zypper -q clean
  fi | tail -5
  printf '[plugins]\n    ebpf = no\n    ebpf-go = no\n# changed by the administrator\n' >> /etc/netdata/netdata.conf
  # As kickstart does it. Only the packages of Debian enable the service themselves.
  systemctl enable netdata
}

# The package of the distribution itself, if it has one.
distribution() {
  mkdir -p /etc/netdata
  if command -v apt-get > /dev/null; then
    apt-get update -qq
    apt-get install -y -q netdata | tail -5
  elif command -v dnf > /dev/null; then
    dnf install -y netdata | tail -5
  else
    return 1
  fi
  printf '[plugins]\n    ebpf = no\n    ebpf-go = no\n[ml]\n    enabled = no\n' >> /etc/netdata/netdata.conf
  systemctl enable netdata
}

"$1"
