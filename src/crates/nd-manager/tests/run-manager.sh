#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs the tests of the commands and the service as root in throwaway containers.
#
# usage: run-manager.sh [IMAGE [WORD...]]
#   IMAGE  defaults to debian:13
#   WORD   runs only the tests whose names contain one of the words
#
# TEST_BINARY names a test binary that is already built, such as the one of static-test-binary.sh, for images with an older C
# library than this host's. STRIDE=5 kills the manager only at every fifth step. CAPS="SYS_ADMIN SYS_PTRACE" adds these
# capabilities, which special_namespaces needs.

set -euo pipefail

image=${1:-debian:13}
[ $# -eq 0 ] || shift
test_binary=${TEST_BINARY:-}
[ -z "${test_binary}" ] || test_binary=$(realpath "${test_binary}")
cd "$(dirname "$0")/.."

if [ -z "${test_binary}" ]; then
  test_binary=$(cargo test --offline -p nd-manager --test manager --no-run --message-format=json 2>/dev/null |
    sed -n 's/.*"name":"manager".*"executable":"\([^"]*\)".*/\1/p')
fi
[ -x "${test_binary}" ] || { echo "cannot build the test binary" >&2; exit 1; }

# A client that is killed, as by timeout, leaves its container running.
container="nd-manager-commands-$$"
trap 'docker rm -f "${container}" >/dev/null 2>&1 || true' EXIT
trap 'exit 1' INT TERM

caps=()
for cap in ${CAPS:-}; do
  caps+=("--cap-add=${cap}")
done

run() { # OPTIONS_OF_THE_STORE [WORD...]
  local options=$1
  shift
  docker run --rm --init --name "${container}" "${caps[@]}" --network=none --memory=1g --pids-limit=500 -e STRIDE="${STRIDE:-1}" \
    --tmpfs "/var/lib/netdata-manager:size=200m,mode=0755,${options}" --tmpfs /opt/t:exec,mode=0755,size=200m \
    -v "${test_binary}:/manager:ro" "${image}" timeout 1500 /manager driver "$@" &
  # In the background, so a signal runs the trap at once.
  wait $!
}

run exec "$@"
[ $# -eq 0 ] || exit 0
run noexec special_noexec
# With other containers inside this one.
caps=(--cap-add=SYS_ADMIN --cap-add=SYS_PTRACE)
run exec special_namespaces
