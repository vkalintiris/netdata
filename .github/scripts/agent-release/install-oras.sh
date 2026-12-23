#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Installs oras, which copies releases to a registry as they are, for the next steps of a job on linux/amd64.
#
# usage: install-oras.sh DIR

set -euo pipefail
. "$(dirname "$0")/lib.sh"

version=1.5.0
sha256=a3f9600ede822fa0eacc1160cb27243c1253f62cf2ddada7bebe203c551e6bb6

dir=${1:?usage: install-oras.sh DIR}
make_scratch
curl --fail --location --silent --show-error --retry 5 --proto '=https' --output "${scratch}/oras.tar.gz" \
  "https://github.com/oras-project/oras/releases/download/v${version}/oras_${version}_linux_amd64.tar.gz"
echo "${sha256}  ${scratch}/oras.tar.gz" | sha256sum --check --strict --quiet
tar -x -z -f "${scratch}/oras.tar.gz" -C "${scratch}" oras
install -D -m 0755 "${scratch}/oras" "${dir}/oras"
"${dir}/oras" version
[ -z "${GITHUB_PATH:-}" ] || realpath "${dir}" >> "${GITHUB_PATH}"
