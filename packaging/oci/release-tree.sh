#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Makes the tree of a release from an installed static build.
#
# usage: release-tree.sh INSTALLED POLICY OUT
#   INSTALLED  the install path of the static build, such as /opt/netdata. It is not changed
#   POLICY     src/crates/nd-manager/policy.json
#   OUT        a new directory
#
# It moves and drops only what it names. nd-build-release refuses what it does not know, so a new file in the build
# needs a decision here or in components.json.

set -eu

[ $# -eq 3 ] || { sed -n 's/^# \{0,1\}//; 5,8p' "$0" >&2; exit 2; }
installed=$1
policy=$2
out=$3

[ -d "${installed}/usr/libexec/netdata/plugins.d" ] || { echo >&2 "${installed} is not an installed static build"; exit 1; }
[ -f "${policy}" ] || { echo >&2 "${policy} is not a file"; exit 1; }
mkdir "${out}"

# Keeps the owners, for the checks, but not file capabilities.
cp -dpR "${installed}/." "${out}/"
mkdir -p "${out}/usr/sbin" "${out}/usr/share/netdata/ssl" "${out}/usr/lib/netdata/nd-manager"
cp "${policy}" "${out}/usr/lib/netdata/nd-manager/policy.json"
cd "${out}"

# The static installer hides the Agent behind a wrapper that knows its absolute path. nd-manager starts it directly.
if [ -f bin/srv/netdata ]; then
  rm -f bin/netdata bin/srv/netdata-claim.sh
  mv bin/srv/netdata usr/sbin/netdata
  rmdir bin/srv
fi

# Only what must come before the programs of the system in PATH stays in bin/.
for name in log2journal nd-mcp nd-run netdata netdata-claim.sh netdata-support-bundle netdatacli systemd-cat-native \
  topology-ip-intel-downloader; do
  if [ -f "bin/${name}" ]; then
    mv "bin/${name}" "usr/sbin/${name}"
  fi
done

if [ -f share/ssl/certs/ca-certificates.crt ]; then
  # On some systems this is a link to a file that only they have.
  cp -L share/ssl/certs/ca-certificates.crt usr/share/netdata/ssl/ca-certificates.crt
fi

# Configuration and state, which stay outside of releases, the static installer, and documentation of bash.
rm -rf etc var system share bin/bashbug

# What the package and nd-manager do instead: services, updates, removal.
rm -rf usr/lib/netdata/system
rm -f usr/lib/netdata/conf.d/netdata-updater.conf \
  usr/libexec/netdata/install-service.sh \
  usr/libexec/netdata/netdata-uninstaller.sh \
  usr/libexec/netdata/netdata-updater.sh

# nd-manager gives the privileges.
find . -type f \( -perm -4000 -o -perm -2000 -o -perm -1000 \) -exec chmod u-s,g-s,-t {} +
