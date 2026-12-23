#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Checks that no image is built from a release that is damaged or that another key signed.
#
# usage: run-build.sh PROGRAMS RELEASE OTHER_PROGRAMS
#   PROGRAMS, RELEASE  as for make-image.sh
#   OTHER_PROGRAMS     as PROGRAMS, but its nd-manager trusts another key

set -uo pipefail

usage="usage: run-build.sh PROGRAMS RELEASE OTHER_PROGRAMS"
programs=$(realpath "${1:?${usage}}")
release=$(realpath "${2:?${usage}}")
other=$(realpath "${3:?${usage}}")
make=$(realpath "$(dirname "$0")/../make-image.sh")
tag=nd-image-build-test:$$
tmp=$(mktemp -d "${TMPDIR:-/tmp}/nd-image-build.XXXXXX")
trap 'rm -rf "${tmp}"; docker image rm "${tag}" > /dev/null 2>&1' EXIT
trap 'exit 1' INT TERM
failed=0

# Stops before the last stage, which would only copy what this one has.
build() { # NAME WANTED_TEXT PROGRAMS RELEASE: must fail with this text
  if "${make}" "$3" "$4" "${tag}" regular-release > "${tmp}/log" 2>&1; then
    echo "FAIL $1: it was built"
  elif ! grep -q -- "$2" "${tmp}/log"; then
    echo "FAIL $1: $(grep nd-manager: "${tmp}/log" | tail -2)"
  else
    echo "ok   $1: $(grep -o "nd-manager: .*" "${tmp}/log" | tail -1 | cut -c1-200)"
    return
  fi
  failed=$((failed + 1))
}

if "${make}" "${programs}" "${release}" "${tag}" regular-release > "${tmp}/log" 2>&1; then
  echo "ok   the release as it is"
else
  echo "FAIL the release as it is: $(tail -3 "${tmp}/log")"
  failed=1
fi

build "a release that another key signed" "sign" "${other}" "${release}"

cp -R "${release}" "${tmp}/release"
largest=$(find "${tmp}/release/blobs" -type f -printf '%s %p\n' | sort -n | tail -1 | cut -d' ' -f2)
printf 'x' | dd of="${largest}" bs=1 seek=1000 conv=notrunc status=none
build "a changed byte" "digest" "${programs}" "${tmp}/release"

rm "${largest}"
build "a missing file" "No such file\|not found\|missing" "${programs}" "${tmp}/release"

echo "${failed} failed"
[ "${failed}" -eq 0 ]
