#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs the privileged tests as root in a throwaway container.
#
# usage: run-privileged.sh [IMAGE]
#   IMAGE  defaults to debian:13
#
# TEST_BINARY names a test binary that is already built, such as a static one for images with an older C library than
# this host's.

set -euo pipefail

image=${1:-debian:13}
test_binary=${TEST_BINARY:-}
[ -z "${test_binary}" ] || test_binary=$(realpath "${test_binary}")
cd "$(dirname "$0")/.."

if [ -z "${test_binary}" ]; then
  test_binary=$(cargo test --offline -p nd-release --features builder --test privileged --no-run --message-format=json 2>/dev/null |
    sed -n 's/.*"name":"privileged".*"executable":"\([^"]*\)".*/\1/p')
fi
[ -x "${test_binary}" ] || { echo "cannot build the test binary" >&2; exit 1; }

# A client that is killed, as by timeout, leaves its container running.
container="nd-release-test-$$"
trap 'docker rm -f "${container}" >/dev/null 2>&1 || true' EXIT
trap 'exit 1' INT TERM

docker run --rm --init --name "${container}" --network=none --memory=1g \
  --tmpfs /work:exec,mode=0755 --tmpfs /small:size=100m,mode=0755 --tmpfs /few:nr_inodes=200,mode=0755 \
  -v "${test_binary}:/privileged:ro" "${image}" /privileged &
# In the background, so a signal runs the trap at once.
wait $!
