#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Builds the Docker images from a release that is not published yet, for this processor, and checks them.
#
# usage: try-image.sh RELEASE PROGRAMS [CASE]...
#   RELEASE   release.tar
#   PROGRAMS  a directory of make-manager.sh, for this processor
#   CASE      of packaging/manager/docker/tests/run-image.sh. By default all of them
#
# Needs docker with buildx. OLD_IMAGE is an image of version 2, whose volumes the new one takes over.

set -euo pipefail
. "$(dirname "$0")/lib.sh"

usage="usage: try-image.sh RELEASE PROGRAMS [CASE]..."
release=${1:?${usage}} programs=${2:?${usage}}
shift 2
here=$(realpath "$(dirname "$0")")
docker=${here}/../../../packaging/manager/docker
tag=agent-release-image-$$
make_scratch
trap 'docker rmi -f "${tag}:regular" "${tag}:dem" > /dev/null 2>&1 || true; rm -rf "${scratch}"' EXIT

GITHUB_OUTPUT=/dev/null "${here}/../docker-release.sh" "${release}" "${programs}" "${scratch}/image"
"${docker}/make-image.sh" "${scratch}/image/programs" "${scratch}/image/release" "${tag}:regular"
"${here}/../docker-check-files.sh" "${tag}:regular" regular
OLD_IMAGE=${OLD_IMAGE:-netdata/netdata:v2.13.1} "${docker}/tests/run-image.sh" "${tag}:regular" "$@" ||
  fail "the image of this release does not work"
# The browser runtime of a release comes from another workflow, so a trial has none.
"${docker}/make-image.sh" "${scratch}/image/programs" "${scratch}/image/release" "${tag}:dem" dem-without-runtime
"${here}/../docker-check-files.sh" "${tag}:dem" dem
