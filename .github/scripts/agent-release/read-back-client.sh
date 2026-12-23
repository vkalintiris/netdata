#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Installs a published release through its public address with nd-manager, as systems do, in a container.
#
# usage: read-back-client.sh RELEASE REPOSITORY PROGRAMS [IMAGE]
#   RELEASE     what publish.sh got
#   REPOSITORY  as for publish.sh
#   PROGRAMS    a directory with the nd-manager of the same version, for this processor
#   IMAGE       by default debian:13
#
# NETWORK names the network of the container.

set -euo pipefail
. "$(dirname "$0")/lib.sh"

usage="usage: read-back-client.sh RELEASE REPOSITORY PROGRAMS [IMAGE]"
: "${3:?${usage}}"
release=$1 REPOSITORY=$2 programs=$(realpath "$3") image=${4:-debian:13}
make_scratch
open_layout "${release}"
open_document "${scratch}/ours"

# All components of this platform.
platform=linux/$(docker version --format '{{.Server.Arch}}')
{
  echo "updates: package"
  jq -c --arg platform "${platform}" '{components: [.components | to_entries[] | select(.value.platforms[$platform]) | .key]}' \
    "${scratch}/ours/release.json" | sed 's/^{"components":\(.*\)}$/components: \1/'
  echo "download:"
  echo "  sources: [{repository: '${REPOSITORY}'}]"
} > "${scratch}/config.yaml"
# An artifact of GitHub has lost its mode.
install -m 0755 "${programs}/nd-manager" "${scratch}/nd-manager"
container="agent-release-read-back-$$"
trap 'docker rm -f "${container}" > /dev/null 2>&1 || true; rm -rf "${scratch}"' EXIT
authorities=${SSL_CERT_FILE:-/etc/ssl/certs/ca-certificates.crt}
docker run --rm --name "${container}" --memory=2g --pids-limit=500 ${NETWORK:+--network "${NETWORK}"} \
  -v "${scratch}/nd-manager:/usr/sbin/nd-manager:ro" -v "${scratch}/config.yaml:/config.yaml:ro" \
  -v "$(realpath "${authorities}"):/etc/ssl/certs/ca-certificates.crt:ro" -e VERSION="${version}" "${image}" bash -euc '
    for user in netdata netdata-fetch; do useradd --system --user-group --no-create-home "${user}"; done
    install -D -m 0644 /config.yaml /etc/netdata-manager/config.yaml
    nd-manager update
    nd-manager verify
    nd-manager status --json | tr -d " \n" | grep -q "\"active\":{[^}]*\"version\":\"${VERSION}\""
  ' || fail "nd-manager cannot install ${version} from ${REPOSITORY}"
echo "${version} can be installed from ${REPOSITORY}"
