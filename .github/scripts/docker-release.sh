#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Prepares what packaging/manager/docker/Dockerfile needs from the artifacts of agent-release.yml.
#
# usage: docker-release.sh RELEASE PROGRAMS OUT
#   RELEASE   release.tar
#   PROGRAMS  a directory of make-manager.sh, for the processor of the image
#   OUT       a new directory: 'release' has the release as an OCI layout, and 'programs' has nd-manager
#
# Outputs: contexts, for the input 'build-contexts' of docker/build-push-action. The Dockerfile checks the signature.

set -euo pipefail

usage="usage: docker-release.sh RELEASE PROGRAMS OUT"
release=${1:?${usage}} programs=${2:?${usage}} out=${3:?${usage}}
[[ ${out} != *[,$'\n']* ]] || { echo "::error::'${out}' cannot be the name of a context" >&2; exit 1; }
mkdir "${out}" "${out}/release" "${out}/programs"
out=$(realpath "${out}")
tar -x --no-same-owner --no-same-permissions -f "${release}" -C "${out}/release"
# An artifact of GitHub has lost its mode.
install -m 0755 "${programs}/nd-manager" "${out}/programs/nd-manager"
printf 'contexts<<END\nprograms=%s\nrelease=%s\nEND\n' "${out}/programs" "${out}/release" >> "${GITHUB_OUTPUT:-/dev/stdout}"
