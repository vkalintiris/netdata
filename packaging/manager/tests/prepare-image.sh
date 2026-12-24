#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Makes the images that run-package.sh needs, from the image of a distribution. Needs the network.
#
# usage: prepare-image.sh BASE TAG
#   BASE  such as debian:13, ubuntu:24.04, almalinux:9, fedora:43 or opensuse/leap:16.0
#   TAG   for the result: TAG has systemd, cron and the like. TAG-old also has the Netdata packages of OLD_VERSION, and
#         TAG-distribution those of the distribution itself, if it has any
#
# OLD_VERSION is 2.13.1 by default. OLD_PACKAGES names a directory that has these packages already.

set -euo pipefail

usage="usage: prepare-image.sh BASE TAG"
base=${1:?${usage}}
tag=${2:?${usage}}
tests=$(realpath "$(dirname "$0")")
container="netdata-package-image-$$"
trap 'docker rm -f "${container}" >/dev/null 2>&1 || true' EXIT
trap 'exit 1' INT TERM

options=()
[ -z "${OLD_PACKAGES:-}" ] || options=(-v "$(realpath "${OLD_PACKAGES}"):/packages:ro")

step() { # IMAGE STEP RESULT
  docker run --name "${container}" --memory=2g --pids-limit=4000 -e OLD_VERSION="${OLD_VERSION:-2.13.1}" \
    -v "${tests}:/tests:ro" "${options[@]}" "$1" bash /tests/prepare-in-image.sh "$2" &
  # In the background, so a signal runs the trap at once.
  if ! wait $!; then
    docker rm "${container}" > /dev/null
    return 1
  fi
  # Not all systems have it in /usr.
  docker commit -c 'CMD ["/lib/systemd/systemd"]' -c 'STOPSIGNAL SIGRTMIN+3' "${container}" "$3" > /dev/null
  docker rm "${container}" > /dev/null
  echo "$3"
}

step "${base}" tools "${tag}"
step "${tag}" old "${tag}-old"
step "${tag}" distribution "${tag}-distribution" || echo "the distribution has no such package"
