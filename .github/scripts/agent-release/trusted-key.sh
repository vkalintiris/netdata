#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Writes the key that nd-manager trusts, from its source, for the scripts that check a release as clients do.
#
# usage: trusted-key.sh OUT
#   OUT  a new directory. It gets 'key.asc' and 'fingerprint'

set -euo pipefail
. "$(dirname "$0")/lib.sh"

out=${1:?usage: trusted-key.sh OUT}
crate=$(realpath "$(dirname "$0")/../../../src/crates/nd-manager")
fingerprint=$(sed -n '/^const KEYS/,/^)/s/^ *"\([0-9A-F]\{40\}\)",$/\1/p' "${crate}/src/package.rs")
[[ ${fingerprint} =~ ^[0-9A-F]{40}$ ]] || fail "cannot find exactly one key in package.rs"
mkdir "${out}"
echo "${fingerprint}" > "${out}/fingerprint"
cp "${crate}/keys/netdatabot.asc" "${out}/key.asc"
