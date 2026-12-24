#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Gets the newest static installer of version 2 for this processor, from which try.sh starts an update.
#
# usage: get-static.sh OUT

set -euo pipefail
. "$(dirname "$0")/lib.sh"

out=${1:?usage: get-static.sh OUT}
# Not a nightly: when they have version 3, nothing there says which was the last one with version 2.
url=https://artifacts.netdata.cloud/stable/2
make_scratch
get() { curl --fail --silent --show-error --location --proto '=https' --retry 5 --retry-all-errors --connect-timeout 20 --max-time 1800 "$@"; }

get --output "${scratch}/Manifest" "${url}/Manifest" || fail "cannot read ${url}/Manifest"
read -r name _ sum < <(grep -E "^netdata-$(uname -m)-v2\.[0-9]+\.[0-9]+\.gz\.run [0-9]+ [0-9a-f]{64}$" "${scratch}/Manifest") ||
  fail "there is no static installer of version 2 for $(uname -m) in ${url}"
get --output "${out}" "${url}/${name}" || fail "cannot get ${name}"
echo "${sum}  ${out}" | sha256sum --check --strict || fail "${name} is not what its list says"
echo "${name}"
