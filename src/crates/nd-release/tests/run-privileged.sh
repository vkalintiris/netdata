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
name="nd-release-test-$$"
trap 'docker rm -f "${name}" >/dev/null 2>&1 || true; docker rmi "${name}" >/dev/null 2>&1 || true' EXIT
trap 'exit 1' INT TERM

# usage: run DOCKER_ARGS... -- IMAGE [TEST_ARGS...]
run() {
  local docker_args=()
  while [ "$1" != "--" ]; do docker_args+=("$1"); shift; done
  shift
  local from=$1
  shift
  docker run --init --name "${name}" --network=none --memory=1g --pids-limit=200 --tmpfs /work:exec,mode=0755 \
    -v "${test_binary}:/privileged:ro" "${docker_args[@]}" "${from}" /privileged "$@" &
  # In the background, so a signal runs the trap at once.
  wait $!
}

run --rm --tmpfs /small:size=100m,mode=0755 --tmpfs /few:nr_inodes=200,mode=0755 -- "${image}"

# A store that came with the image of its container.
case $(docker info --format '{{.Driver}}') in
overlay*)
  run -- "${image}" fill-image
  docker commit "${name}" "${name}" >/dev/null
  docker rm "${name}" >/dev/null
  run --rm -- "${name}" use-image
  ;;
*) echo "not run: a_release_in_the_image_cannot_be_removed needs overlayfs" ;;
esac
