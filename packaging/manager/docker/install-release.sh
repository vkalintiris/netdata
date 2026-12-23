#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# A step of the Dockerfile: installs the release in /release, and puts its directory where the image has it.
# BUILD_VERSION is the version that the image will name.

set -euo pipefail

nd-manager update --from /release

# This one is signed.
version=$(nd-manager status --json | jq -re .active.version)
manager=$(nd-manager status --json | jq -re .package)
if [ "${version}" != "${BUILD_VERSION:-}" ]; then
  echo "the release has the version ${version}, and the image would name ${BUILD_VERSION:-none}" >&2
  exit 1
fi
if [ "${version}" != "${manager}" ]; then
  echo "the release has the version ${version}, and nd-manager ${manager}: build the programs for this release" >&2
  exit 1
fi

mv "$(readlink -e /var/lib/netdata-manager/store/current)" /image/opt/netdata-release
