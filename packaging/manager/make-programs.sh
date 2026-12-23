#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Builds the static programs of the package. One build serves all distributions of an architecture.
#
# usage: make-programs.sh DIR VERSION [IMAGE]
#   DIR      gets nd-manager, and keeps the build in DIR/target
#   VERSION  of the package, such as v3.0.0 or v3.0.0-12-nightly. It is built into nd-manager, which installs no release
#            that is older
#   IMAGE    defaults to netdata/static-builder:v1. It decides the architecture
#
# CRATES is the workspace to build, by default the one of this repository.

set -euo pipefail

usage="usage: make-programs.sh DIR VERSION [IMAGE]"
mkdir -p "${1:?${usage}}"
out=$(realpath "$1")
version=${2:?${usage}}
image=${3:-netdata/static-builder:v1}
crates=$(realpath "${CRATES:-$(dirname "$0")/../../src/crates}")
cargo_home=${CARGO_HOME:-${HOME}/.cargo}

if ! [[ ${version} =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9]+-nightly)?$ ]]; then
  echo "'${version}' is not a version like v3.0.0 or v3.0.0-12-nightly" >&2
  exit 2
fi

# Offline, so that the build gets nothing but what Cargo.lock names: 'cargo fetch --locked' gets the sources before.
docker run --rm --network=none --memory="${MEMORY:-5g}" --user "$(id -u):$(id -g)" \
  -e CARGO_HOME=/tmp/cargo -e CARGO_TARGET_DIR=/out/target -e NETDATA_VERSION="${version}" -e JOBS="${JOBS:-6}" \
  -v "${crates}:/crates:ro" -v "${cargo_home}:/host-cargo:ro" -v "${out}:/out" -w /crates \
  "${image}" sh -euc '
    mkdir /tmp/cargo
    ln -s /host-cargo/registry /host-cargo/git /tmp/cargo/
    # Alpine links dynamically by default. With --target the flag does not reach build scripts and macros.
    host=$(rustc -vV | sed -n "s/^host: //p")
    export RUSTFLAGS="-C target-feature=+crt-static --remap-path-prefix=/host-cargo=/cargo --remap-path-prefix=/tmp/cargo=/cargo"
    cargo build --release --locked --offline -j "${JOBS}" --target "${host}" -p nd-manager --bins
    strip --strip-debug -o /out/nd-manager "/out/target/${host}/release/nd-manager"
  '

if [[ $(readelf -l "${out}/nd-manager") == *INTERP* ]]; then
  echo "nd-manager is not static" >&2
  exit 1
fi
