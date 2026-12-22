#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Makes the tree of a release from the files of a static build with the prefix /. packaging/makeself/build-static.sh
# runs it when it builds for a release.
#
# usage: release-tree.sh INSTALLED POLICY OUT
#   INSTALLED  the directory that the build was installed into. It is not changed
#   POLICY     src/crates/nd-manager/policy.json
#   OUT        a new directory
#
# It moves and drops only what it names. nd-build-release refuses what it does not know, so a new file in the build
# needs a decision here or in components.json.

set -eu
umask 022

[ $# -eq 3 ] || { sed -n 's/^# \{0,1\}//; 6,9p' "$0" >&2; exit 2; }
installed=$1
policy=$2
out=$3

if [ ! -f "${installed}/usr/sbin/netdata" ] || [ -L "${installed}/usr/sbin" ] || [ -e "${installed}/bin/srv" ]; then
  # In a build for /opt/netdata, the programs would look there for their files.
  echo >&2 "${installed} is not a static build for a release"
  exit 1
fi
[ -f "${policy}" ] || { echo >&2 "${policy} is not a file"; exit 1; }
mkdir "${out}"

# Keeps the owners, for the checks, but not file capabilities.
cp -dpR "${installed}/." "${out}/"
mkdir -p "${out}/usr/share/netdata/ssl" "${out}/usr/lib/netdata/nd-manager"
cp "${policy}" "${out}/usr/lib/netdata/nd-manager/policy.json"
CDPATH='' cd -- "${out}"

# On some systems this is a link to a file that only they have.
cp -L share/ssl/certs/ca-certificates.crt usr/share/netdata/ssl/ca-certificates.crt

# Configuration and state, which stay outside of releases, and what bash installs for its users.
rm -rf etc var share bin/bashbug

# What the package and nd-manager do instead: services, updates, removal.
rm -rf usr/lib/netdata/system
rm -f usr/lib/netdata/conf.d/netdata-updater.conf \
  usr/libexec/netdata/install-service.sh \
  usr/libexec/netdata/netdata-uninstaller.sh \
  usr/libexec/netdata/netdata-updater.sh

# nd-manager gives the privileges.
find . -type f \( -perm -4000 -o -perm -2000 -o -perm -1000 \) -exec chmod u-s,g-s,-t {} +
