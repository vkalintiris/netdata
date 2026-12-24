#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Builds nd-manager for one processor, its packages, and the archive for systems without packages.
#
# usage: make-manager.sh ARCH VERSION MODE KEYS OUT
#   ARCH     as uname -m prints it. The builder image decides it, so this machine must be able to run such programs
#   VERSION  of the release that it belongs to
#   MODE     'release', or 'trial' for an nd-manager that trusts only the key in KEYS
#   KEYS     a directory of the job that signs. Not used for a release, whose nd-manager trusts the key in its source
#   OUT      a new directory. It gets 'nd-manager', 'deb', 'rpm' and 'archive'

set -euo pipefail
. "$(dirname "$0")/lib.sh"

usage="usage: make-manager.sh ARCH VERSION MODE KEYS OUT"
: "${5:?${usage}}"
arch=$1 version=$2 mode=$3 keys=$4 out=$5
repo=$(realpath "$(dirname "$0")/../../..")
builder=netdata/static-builder:v1
platform=$("${repo}/packaging/makeself/uname2platform.sh" "${arch}")
make_scratch
mkdir "${out}"

docker image inspect "${builder}" > /dev/null 2>&1 || docker pull --quiet --platform "${platform}" "${builder}"
# The build itself has no network.
cargo fetch --locked --manifest-path "${repo}/src/crates/Cargo.toml"
case ${mode} in
  release) "${repo}/packaging/manager/make-programs.sh" "${scratch}/programs" "${version}" "${builder}" ;;
  trial)
    "${repo}/packaging/manager/docker/tests/test-manager.sh" "${keys}/key.asc" "$(< "${keys}/fingerprint")" \
      "${scratch}/programs" "${version}" "${builder}"
    ;;
  *) fail "the mode is '${mode}', and not 'release' or 'trial'" ;;
esac
# The packages would name the processor that they were asked for, whatever is in them.
found=$(readelf -h "${scratch}/programs/nd-manager" | sed -n 's/^ *Machine: *//p')
case "${arch} ${found}" in
  "x86_64 "*X86-64 | "aarch64 "*AArch64 | "armv7l "*ARM) ;;
  *) fail "nd-manager is for '${found}', and not for ${arch}" ;;
esac
install -m 0755 "${scratch}/programs/nd-manager" "${out}/nd-manager"
ARCH=${arch} "${repo}/packaging/manager/make-packages.sh" "${out}" "${version}" "${out}"
