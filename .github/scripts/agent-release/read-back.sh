#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Compares a published release with the one that was built, file by file and for all processors, through the public address.
#
# usage: read-back.sh RELEASE KEYS REPOSITORY DIGEST
#   RELEASE     what publish.sh got
#   KEYS        a directory of trusted-key.sh
#   REPOSITORY  as for publish.sh
#   DIGEST      as publish.sh reported it

set -euo pipefail
. "$(dirname "$0")/lib.sh"

usage="usage: read-back.sh RELEASE KEYS REPOSITORY DIGEST"
: "${4:?${usage}}"
release=$1 keys=$2 REPOSITORY=$3 digest=$4
make_scratch
open_layout "${release}"

"$(dirname "$0")/get-release.sh" "${REPOSITORY}" "${version}" "${keys}" "${scratch}/published"
found=$(jq -r '.manifests[0].digest' "${scratch}/published/index.json")
[ "${found}" = "${digest}" ] || fail "${version} is ${found}, and not ${digest}"
# All files have their digest as their name, and get-release.sh has compared them. An earlier release with the same document
# has its own signature, and what names that.
open_document "${scratch}/ours"
ours=$(jq -r '.manifests[].digest' "${scratch}/ours/index.json" | while read -r manifest; do
  jq -r 'select(.artifactType == "application/vnd.netdata.component.v1") | .layers[].digest' "$(blob "${manifest}")"
done | sort -u)
while read -r archive; do
  [ -f "${scratch}/published/blobs/sha256/${archive#sha256:}" ] || fail "the published release lacks ${archive}"
done <<< "${ours}"
layout=${scratch}/published index=${found}
open_document "${scratch}/theirs"
cmp "${scratch}/ours/release.json" "${scratch}/theirs/release.json" || fail "the published release has another document"
echo "${version} in ${REPOSITORY} is what was built"
