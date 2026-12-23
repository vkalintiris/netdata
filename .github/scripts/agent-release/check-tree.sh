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

if [ "${arch}" = aarch64 ]; then
  # The machines that build do not have this erratum, so only a look at the programs can find a missing workaround.
  python3 "${scripts}/test-check-a53-erratum-843419.py"
  python3 "${scripts}/check-a53-erratum-843419.py" "${tree}"
fi
