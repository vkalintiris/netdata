#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Checks of a release tree that nd-build-release cannot make. build.yml has the same for the static installers.
#
# usage: check-tree.sh ARCH TREE
#   ARCH  as uname -m prints it

set -euo pipefail
. "$(dirname "$0")/lib.sh"

usage="usage: check-tree.sh ARCH TREE"
arch=${1:?${usage}}
tree=${2:?${usage}}
scripts=$(realpath "$(dirname "$0")/..")

# A build without the stock files makes empty ones or none, and the component would still be there.
for file in README.md topology-ip-asn.mmdb topology-ip-geo.mmdb topology-ip-intel.json; do
  [ -s "${tree}/usr/share/netdata/topology-ip-intel/${file}" ] || fail "topology-ip-intel/${file} is missing or empty"
done

if [ "${arch}" = x86_64 ]; then
  # The oldest one of the supported distributions with glibc. A newer builder or client of IBM would need another.
  oldest=2.28
  client=${tree}/usr/lib/netdata/ibm-mqclient
  newest=$(find "${tree}/usr/libexec/netdata/plugins.d/ibm.d.plugin" "${client}" -type f \( -name '*.plugin' -o -name '*.so' \) \
    -exec objdump -T {} + | grep -o 'GLIBC_[0-9][0-9.]*' | sed 's/GLIBC_//' | sort -uV | tail -1)
  [ -n "${newest}" ] || fail "ibm.d.plugin and its libraries need no glibc"
  [ "$(printf '%s\n' "${newest}" "${oldest}" | sort -V | tail -1)" = "${oldest}" ] ||
    fail "ibm.d.plugin or its libraries need glibc ${newest}, but some distributions have ${oldest}"
  # Nobody may distribute the client without them.
  [ -s "${client}/licenses/English.txt" ] || fail "the licenses of the MQ client are missing"
fi

if [ "${arch}" = aarch64 ]; then
  # The machines that build do not have this erratum, so only a look at the programs can find a missing workaround.
  python3 "${scripts}/test-check-a53-erratum-843419.py"
  python3 "${scripts}/check-a53-erratum-843419.py" "${tree}"
fi
