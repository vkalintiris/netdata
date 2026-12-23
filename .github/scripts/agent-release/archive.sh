#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Turns a release tree into the archives of its platform. The output 'digest-ARCH' is what combine.sh asks for.
#
# usage: archive.sh TOOL ARCH TREE VERSION COMMIT LEVEL OUT
#   TOOL   nd-build-release
#   ARCH   as uname -m prints it
#   LEVEL  of the compression: 19 for a release, 9 for a test
#   OUT    a new directory

set -euo pipefail
. "$(dirname "$0")/lib.sh"

usage="usage: archive.sh TOOL ARCH TREE VERSION COMMIT LEVEL OUT"
: "${7:?${usage}}"
case $2 in
  x86_64) platform=linux/amd64 ;;
  aarch64) platform=linux/arm64 ;;
  armv7l) platform=linux/arm/v7 ;;
  armv6l) platform=linux/arm/v6 ;;
  *) fail "there are no releases for the processor '$2'" ;;
esac
digest=$("$1" archive --tree "$3" --platform "${platform}" --version "$4" --commit "$5" --level "$6" --out "$7" \
  --components "$(dirname "$0")/../../../packaging/oci/components.json")
is_digest "${digest}" || fail "nd-build-release printed '${digest}', which is not a digest"
output "digest-$2" "${digest}"
