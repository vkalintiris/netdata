#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs the Agent of a release tree under nd-manager, and the privileged tests of nd-manager with the plugins of the tree.
#
# usage: test-tree.sh ARCH TREE VERSION WORK
#   ARCH     as uname -m prints it. This machine must be able to run such programs
#   VERSION  of the release
#   WORK     a new directory for what gets built

set -euo pipefail
. "$(dirname "$0")/lib.sh"

usage="usage: test-tree.sh ARCH TREE VERSION WORK"
: "${4:?${usage}}"
arch=$1 tree=$(realpath "$2") version=$3 work=$4
repo=$(realpath "$(dirname "$0")/../../..")
tests=${repo}/src/crates/nd-manager/tests
platform=$("${repo}/packaging/makeself/uname2platform.sh" "${arch}")
mkdir "${work}"

# One with the C library of today and one of 2018.
images=(debian:13 almalinux:8)
# There is none for ARMv7.
[ "${arch}" != armv7l ] || images=(debian:13)
# The builder too: without a platform, an ARMv7 build would get the image for the 64-bit processor of the machine.
for image in "${images[@]}" netdata/static-builder:v1; do
  docker image inspect "${image}" > /dev/null 2>&1 || docker pull --quiet --platform "${platform}" "${image}"
done

cargo fetch --locked --manifest-path "${repo}/src/crates/Cargo.toml"
# Which key it trusts does not matter here.
"${repo}/packaging/manager/make-programs.sh" "${work}/programs" "${version}"
"${tests}/run-release.sh" "${tree}" "${work}/programs/nd-manager" "${images[@]}"

mkdir "${work}/plugins"
cp "${tree}/usr/libexec/netdata/plugins.d/apps.plugin" "${tree}/usr/libexec/netdata/plugins.d/ndsudo" \
  "${tree}/usr/lib/netdata/conf.d/apps_groups.conf" "${work}/plugins/"
binary=$("${tests}/static-test-binary.sh" "${work}/privileged" | tail -1)
for image in "${images[@]}"; do
  TEST_BINARY=${binary} "${tests}/run-privileged.sh" "${work}/plugins" "${image}"
done
