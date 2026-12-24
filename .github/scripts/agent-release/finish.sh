#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Puts the signed release together, and checks it with the key that clients have.
#
# usage: finish.sh TOOL MODE PROCESSORS DOCUMENT DIGEST SIGNATURE KEYS ARCHIVES OUT
#   TOOL, MODE, PROCESSORS, ARCHIVES  as for combine.sh
#   DOCUMENT    release.json
#   DIGEST      its digest, as the job reported it that wrote it
#   SIGNATURE   release.json.sig
#   KEYS        a directory of trusted-key.sh, and not the key that came with the signature
#   OUT         a new directory. It gets 'layout', and 'release.tar' with the same. 'files' has the release once for each
#               processor, as netdata-release-ARCH-VERSION.tar, for systems that cannot reach a registry

set -euo pipefail
. "$(dirname "$0")/lib.sh"

usage="usage: finish.sh TOOL MODE PROCESSORS DOCUMENT DIGEST SIGNATURE KEYS ARCHIVES OUT"
: "${9:?${usage}}"
tool=$1 mode=$2 document=$4 digest=$5 signature=$6 keys=$7 archives=$8 out=$9
read -ra processors <<< "$3"

options=()
[ "${mode}" != trial ] || options+=(--partial)
directories=()
for processor in "${processors[@]}"; do
  directories+=("${archives}/archives-${processor}")
done
trusted=(--public-key "${keys}/key.asc" --fingerprint "$(< "${keys}/fingerprint")")
mkdir "${out}"
"${tool}" finish --document "${document}" --document-digest "${digest}" --signature "${signature}" "${options[@]}" \
  "${trusted[@]}" --out "${out}/layout" --archive "${out}/release.tar" "${directories[@]}"
version=$(jq -re .version "${document}")
mkdir "${out}/files"
for processor in "${processors[@]}"; do
  "${tool}" extract --release "${out}/layout" --platform "$(platform_of "${processor}")" "${trusted[@]}" \
    --out "${out}/files/netdata-release-${processor}-${version}.tar"
done
