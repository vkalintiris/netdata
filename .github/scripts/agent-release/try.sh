#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Tries a release as its users get it, before anybody can: from a registry, with the packages of the same run, on systems
# with systemd. The registry and the systems are containers in a network that leads nowhere.
#
# usage: try.sh RELEASE FILES PACKAGES KEYS IMAGE [PREVIOUS]
#   RELEASE   release.tar
#   FILES     the directory 'files' of finish.sh
#   PACKAGES  a directory of make-manager.sh, for this processor
#   KEYS      a directory with the key that this nd-manager trusts
#   IMAGE     a TAG of packaging/manager/tests/prepare-image.sh, which also made TAG-old with the packages of 2.13.1
#   PREVIOUS  the release before, which the same key signed: a directory of get-release.sh, or a tar file. Without it, or if
#             it does not exist, nothing tries the way from one release to the next
#
# With DOWNLOADS, it tries the files that go to the download host instead, with the kickstart.sh and the updater of this tree:
#   DOWNLOADS  the directory of one version, from prepare-artifacts.sh
#   STATIC     a static installer of version 2: see get-static.sh
#
# Needs docker and oras.

set -euo pipefail
. "$(dirname "$0")/lib.sh"

usage="usage: try.sh RELEASE FILES PACKAGES KEYS IMAGE [PREVIOUS]"
: "${5:?${usage}}"
DOWNLOADS=${DOWNLOADS:-} STATIC=${STATIC:-}
[ -z "${DOWNLOADS}" ] || : "${STATIC:?${usage}}"
release=$(realpath "$1") files=$(realpath "$2") packages=$(realpath "$3") keys=$4 image=$5 previous=${6:-}
zot=ghcr.io/project-zot/zot-minimal-linux-amd64@sha256:d471b023e81a1654d0c8bc85034d6424a50186af06aeb4f3ea75b69cb75d6568
here=$(realpath "$(dirname "$0")")
seccomp=${here}/../../../packaging/manager/tests/seccomp.json
name="agent-release-try-$$"
make_scratch
trap 'docker rm -fv "${name}" "${name}-registry" > /dev/null 2>&1 || true
  docker network rm "${name}" > /dev/null 2>&1 || true
  rm -rf "${scratch}"' EXIT

mkdir "${scratch}/tls" "${scratch}/store"
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 2 -subj /CN=try-ca \
  -keyout "${scratch}/ca.key" -out "${scratch}/ca.crt" 2> /dev/null
openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj /CN=registry \
  -keyout "${scratch}/tls/server.key" -out "${scratch}/tls/server.csr" 2> /dev/null
openssl x509 -req -in "${scratch}/tls/server.csr" -CA "${scratch}/ca.crt" -CAkey "${scratch}/ca.key" -CAcreateserial -days 2 \
  -extfile <(echo "subjectAltName=DNS:registry,IP:127.0.0.1") -out "${scratch}/tls/server.crt" 2> /dev/null
cat > "${scratch}/zot.json" << 'JSON'
{"distSpecVersion": "1.1.1", "storage": {"rootDirectory": "/store", "gc": false}, "log": {"level": "error"},
 "http": {"address": "0.0.0.0", "port": "5000", "tls": {"cert": "/tls/server.crt", "key": "/tls/server.key"}}}
JSON
docker network create --internal "${name}" > /dev/null
docker run -d --name "${name}-registry" --memory=512m --pids-limit=128 --user "$(id -u):$(id -g)" -p 127.0.0.1::5000 \
  -v "${scratch}/store:/store" -v "${scratch}/tls:/tls:ro" -v "${scratch}/zot.json:/etc/zot/config.json:ro" "${zot}" > /dev/null
docker network connect --alias registry "${name}" "${name}-registry"
address=127.0.0.1:$(docker port "${name}-registry" 5000 | sed 's/.*://')

(
  # Never those of the real registry.
  unset REGISTRY_USER REGISTRY_PASSWORD
  export CURL_CA_BUNDLE=${scratch}/ca.crt SSL_CERT_FILE=${scratch}/ca.crt GITHUB_OUTPUT=${scratch}/published
  curl --silent --show-error --retry 20 --retry-all-errors --retry-delay 1 --output /dev/null "https://${address}/v2/"
  "${here}/publish.sh" "${release}" "${keys}" "${address}/netdata/agent" registry
)
digest=$(sed -n 's/^digest=//p' "${scratch}/published")
version=$(tar -x -O -f "${release}" index.json | jq -re '.manifests[0].annotations["org.opencontainers.image.ref.name"]')
(
  unset REGISTRY_USER REGISTRY_PASSWORD
  export CURL_CA_BUNDLE=${scratch}/ca.crt SSL_CERT_FILE=${scratch}/ca.crt
  "${here}/channel.sh" "${version}" "${digest}" "${keys}" "${address}/netdata/agent" registry
)

# As the job that publishes does it, but before anything is public.
[ -n "${DOWNLOADS}" ] || SSL_CERT_FILE=${scratch}/ca.crt NETWORK=${name} "${here}/read-back-client.sh" "${release}" registry:5000/netdata/agent "${packages}"

options=(--memory=2g --memory-swap=2g --pids-limit=4000 -v "${packages}:/packages:ro" -v "${here}:/try:ro"
  -v "${scratch}/ca.crt:/ca.crt:ro" -v "${files}:/files:ro"
  -v "${here}/../../../packaging/installer/kickstart.sh:/kickstart.sh:ro" -e LC_ALL=C -e DISABLE_TELEMETRY=1)
# What systemd and an Agent need, without --privileged. The Agent must not reach eBPF in the kernel of this machine.
options+=(--cgroupns private --security-opt "seccomp=${seccomp}" --security-opt apparmor=unconfined
  --security-opt writable-cgroups=true --cap-add SYS_ADMIN --cap-add SYS_PTRACE --cap-add DAC_READ_SEARCH)
cases=(new old offline)
before=
if [ -n "${DOWNLOADS}" ]; then
  cases=(downloads static)
  options+=(-v "$(realpath "${DOWNLOADS}"):/downloads:ro" -v "$(realpath "${STATIC}"):/static.run:ro"
    -v "${here}/../../../packaging/installer/netdata-updater.sh:/netdata-updater.sh:ro")
elif [ -n "${previous}" ] && [ -e "${previous}" ]; then
  options+=(-v "$(realpath "${previous}"):/previous:ro")
  if [ -d "${previous}" ]; then before=$(< "${previous}/index.json"); else before=$(tar -x -O -f "${previous}" index.json); fi
  before=$(jq -re '.manifests[0].annotations["org.opencontainers.image.ref.name"]' <<< "${before}")
  cases+=(next)
else
  echo "::notice::There is no release before this one, so nothing tries an update from it."
fi

# The oldest release that this one can return to.
oldest=$(
  make_scratch
  open_layout "${release}"
  open_document "${scratch}/document"
  jq -re '.oldest_rollback' "${scratch}/document/release.json"
)
failed=0
for case in "${cases[@]}"; do
  from=${image}
  [ "${case}" != old ] || from=${image}-old
  echo "== ${from}, ${case}"
  network=${name}
  case ${case} in offline | downloads) network=none ;; esac
  docker run -d --name "${name}" --network "${network}" "${options[@]}" "${from}" > /dev/null
  # In the background, so a signal runs the trap at once.
  timeout 2400 docker exec "${name}" bash /try/try-checks.sh "${case}" "${version}" "${before}" "${oldest}" &
  wait $! || failed=$((failed + 1))
  docker rm -fv "${name}" > /dev/null
done
[ "${failed}" -eq 0 ] || fail "${version} does not work on ${image}"
