#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Builds an nd-manager that trusts another key, for images from a release that was not signed with the key of Netdata: tests,
# and pull requests.
#
# usage: test-manager.sh KEY FINGERPRINT DIR VERSION [IMAGE]
#   KEY          the public key, as text
#   FINGERPRINT  of its primary key, 40 digits
#   DIR, VERSION, IMAGE  as for make-programs.sh

set -euo pipefail

usage="usage: test-manager.sh KEY FINGERPRINT DIR VERSION [IMAGE]"
key=$(realpath "${1:?${usage}}")
fingerprint=${2:?${usage}}
mkdir -p "${3:?${usage}}"
dir=$(realpath "$3")
shift 3
: "${1:?${usage}}"
manager=$(realpath "$(dirname "$0")/../..")

[[ ${fingerprint} =~ ^[0-9A-F]{40}$ ]] || { echo "'${fingerprint}' is not a fingerprint" >&2; exit 2; }

# A copy, because the key is a part of the program and not a setting.
copy=$(mktemp -d "${dir}/crates.XXXXXX")
trap 'rm -rf "${copy}"' EXIT
trap 'exit 1' INT TERM
(cd "${CRATES:-${manager}/../../src/crates}" && tar -c --exclude=./target .) | tar -x -C "${copy}"
own=$(sed -n '/^const KEYS/,/^)/s/^ *"\([0-9A-F]\{40\}\)",$/\1/p' "${copy}/nd-manager/src/package.rs")
[ -n "${own}" ] || { echo "cannot find the key in package.rs" >&2; exit 1; }
sed -i "s/${own}/${fingerprint}/" "${copy}/nd-manager/src/package.rs"
cp "${key}" "${copy}/nd-manager/keys/netdatabot.asc"
CRATES=${copy} "${manager}/make-programs.sh" "${dir}" "$@"
