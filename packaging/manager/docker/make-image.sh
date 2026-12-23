#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Builds the image from finished programs and a signed release.
#
# usage: make-image.sh PROGRAMS RELEASE TAG [TARGET] [OPTION OF DOCKER BUILD]...
#   PROGRAMS  the directory that make-programs.sh filled, with the version of the release
#   RELEASE   the release, as an OCI layout: see packaging/oci/README.md
#   TARGET    'regular' (the default) or 'dem', which also needs --build-context dem-inputs=DIR
#
# 'docker build' gets the options, such as --platform.

set -euo pipefail

usage="usage: make-image.sh PROGRAMS RELEASE TAG [TARGET] [OPTION OF DOCKER BUILD]..."
programs=$(realpath "${1:?${usage}}")
release=$(realpath "${2:?${usage}}")
tag=${3:?${usage}}
target=${4:-regular}
shift $(($# < 4 ? $# : 4))
repo=$(realpath "$(dirname "$0")/../../..")

# The name of the release in the layout should be its version. Nobody signs it, so the build compares the two.
version=$(jq -re '.manifests[0].annotations["org.opencontainers.image.ref.name"]' "${release}/index.json")
epoch=${SOURCE_DATE_EPOCH:-$(git -C "${repo}" log -1 --format=%ct)}

docker buildx build --load --file "${repo}/packaging/manager/docker/Dockerfile" --target "${target}" --tag "${tag}" \
  --build-context "programs=${programs}" --build-context "release=${release}" \
  --build-arg "BUILD_VERSION=${version}" --build-arg "BUILD_DATE=$(date -u -d "@${epoch}" +%Y-%m-%dT%H:%M:%SZ)" \
  "$@" "${repo}"
