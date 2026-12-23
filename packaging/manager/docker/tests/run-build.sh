#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Checks that no image is built from a release that is damaged, that another key signed, or that has another version.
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
    echo "ok   $1: $(grep -o "nd-manager: .*\|the release has the version .*" "${tmp}/log" | tail -1 | cut -c1-200)"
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

version=$(jq -r '.manifests[0].annotations["org.opencontainers.image.ref.name"]' "${release}/index.json")
cp -R "${release}" "${tmp}/renamed"
jq '.manifests[0].annotations["org.opencontainers.image.ref.name"] = "v9.9.9"' "${release}/index.json" > "${tmp}/renamed/index.json"
build "a name that is not the signed version" "the image would name v9.9.9" "${programs}" "${tmp}/renamed"

# The version is a text in the program, and has to keep its length. nd-manager itself refuses a release that needs a later
# one, and names the earliest that will do. With that one, only the comparison is left.
with_version() { # VERSION
  mkdir -p "${tmp}/another"
  sed "s/${version}/$1/g" "${programs}/nd-manager" > "${tmp}/another/nd-manager"
}
with_version "v1${version#v?}"
build "an nd-manager that is too old" "this release needs version" "${tmp}/another" "${release}"
earliest=$(sed -n 's/.*this release needs version \([^ ]*\) .*/\1/p' "${tmp}/log" | head -1)
if [ "${#earliest}" -eq "${#version}" ] && [ "${earliest}" != "${version}" ]; then
  with_version "${earliest}"
  build "an nd-manager of another version" "and nd-manager ${earliest}" "${tmp}/another" "${release}"
else
  echo "skip an nd-manager of another version: the release accepts none that this can make"
fi

cp -R "${release}" "${tmp}/release"
largest=$(find "${tmp}/release/blobs" -type f -printf '%s %p\n' | sort -n | tail -1 | cut -d' ' -f2)
printf 'x' | dd of="${largest}" bs=1 seek=1000 conv=notrunc status=none
build "a changed byte" "digest" "${programs}" "${tmp}/release"

rm "${largest}"
build "a missing file" "No such file\|not found\|missing" "${programs}" "${tmp}/release"

echo "${failed} failed"
[ "${failed}" -eq 0 ]
