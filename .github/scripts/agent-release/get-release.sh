#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Downloads a whole release through its public address, for all processors, and checks everything that it gets.
#
# usage: get-release.sh REPOSITORY VERSION KEYS OUT
#   KEYS  a directory of trusted-key.sh
#   OUT   a new directory for the OCI layout. 'nd-manager update --from OUT' can read it

set -euo pipefail
. "$(dirname "$0")/lib.sh"

usage="usage: get-release.sh REPOSITORY VERSION KEYS OUT"
: "${4:?${usage}}"
REPOSITORY=$1 version=$2 keys=$3 out=$4
is_version "${version}" || fail "'${version}' is not a version"
make_scratch
get_document "${version}" "${scratch}/document" || fail "${version} is not published in ${REPOSITORY}"
check_document "${scratch}/document" "${version}" "${keys}"

blobs=${out}/blobs/sha256
mkdir "${out}"
mkdir -p "${blobs}"
index=$(digest_of "${scratch}/document/index.json")
cp "${scratch}/document/index.json" "${blobs}/${index#sha256:}"
while read -r digest; do
  get_blob manifests "${digest}" "${blobs}/${digest#sha256:}"
  jq -re '.config.digest, .layers[].digest' "${blobs}/${digest#sha256:}" >> "${scratch}/wanted"
done < <(jq -re '.manifests[].digest' "${scratch}/document/index.json")
# Clients go by the document, and not by the manifests.
jq -re '.components[].platforms[].digest' "${scratch}/document/release.json" >> "${scratch}/wanted"
while read -r digest; do
  get_blob blobs "${digest}" "${blobs}/${digest#sha256:}"
done < <(sort -u "${scratch}/wanted")

echo '{"imageLayoutVersion":"1.0.0"}' > "${out}/oci-layout"
jq -n --arg type "${INDEX}" --arg digest "${index}" --arg version "${version}" --argjson size "$(stat -c %s "${blobs}/${index#sha256:}")" \
  '{schemaVersion: 2, manifests: [{mediaType: $type, digest: $digest, size: $size,
    annotations: {"org.opencontainers.image.ref.name": $version}}]}' > "${out}/index.json"
