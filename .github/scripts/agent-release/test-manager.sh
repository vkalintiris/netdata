#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs the tests of nd-manager and of its packages that need containers. They have releases and keys of their own. try.sh
# tries the release of a run.
#
# usage: test-manager.sh WORK IMAGE...
#   WORK   a new directory for what gets built
#   IMAGE  of a distribution, such as debian:13. The packages are installed there, over those of today

set -euo pipefail
. "$(dirname "$0")/lib.sh"

usage="usage: test-manager.sh WORK IMAGE..."
work=${1:?${usage}}
shift
: "${1:?${usage}}"
repo=$(realpath "$(dirname "$0")/../../..")
mkdir "${work}"
work=$(realpath "${work}")

cargo fetch --locked --manifest-path "${repo}/src/crates/Cargo.toml"
binary=$(TEST=manager "${repo}/src/crates/nd-manager/tests/static-test-binary.sh" "${work}/test" | tail -1)
for version in v3.0.0 v3.0.1; do
  "${repo}/packaging/manager/tests/test-programs.sh" "${work}/programs-${version}" "${version}"
  "${repo}/packaging/manager/make-packages.sh" "${work}/programs-${version}" "${version}" "${work}/packages-${version}"
done

for image in "$@"; do
  # Killing it at every step takes hours.
  TEST_BINARY=${binary} STRIDE=${STRIDE:-7} "${repo}/src/crates/nd-manager/tests/run-manager.sh" "${image}"
  tag="package-test:$(tr -c '[:alnum:]\n' - <<< "${image}")"
  "${repo}/packaging/manager/tests/prepare-image.sh" "${image}" "${tag}"
  MANAGER=${binary} "${repo}/packaging/manager/tests/run-package.sh" "${work}/packages-v3.0.0" "${work}/packages-v3.0.1" "${tag}"
done
