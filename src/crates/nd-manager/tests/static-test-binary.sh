#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Builds a test binary statically, for run-privileged.sh or run-manager.sh on distributions with an old C library.
# It uses the musl Rust toolchain of the static builder image, so the host needs none.
#
# usage: static-test-binary.sh DIR [IMAGE]
#   DIR    keeps the build; the last line of the output is the path of the binary
#   IMAGE  defaults to netdata/static-builder:v1
#
# TEST=manager builds the one of run-manager.sh.

set -euo pipefail

mkdir -p "${1:?usage: static-test-binary.sh DIR [IMAGE]}"
target=$(realpath "$1")
image=${2:-netdata/static-builder:v1}
test=${TEST:-privileged}
crates=$(realpath "$(dirname "$0")/../..")
cargo_home=${CARGO_HOME:-${HOME}/.cargo}

# Offline: the host must already hold the sources of the workspace, as it does after a build of this crate.
binary=$(docker run --rm --network=none --memory=4g --user "$(id -u):$(id -g)" \
  -e CARGO_HOME=/tmp/cargo -e CARGO_TARGET_DIR=/target -e TEST="${test}" \
  -v "${crates}:/crates:ro" -v "${cargo_home}:/host-cargo:ro" -v "${target}:/target" -w /crates \
  "${image}" sh -euc '
    mkdir /tmp/cargo
    ln -s /host-cargo/registry /host-cargo/git /tmp/cargo/
    # Alpine links dynamically by default. With --target the flag does not reach build scripts and macros.
    host=$(rustc -vV | sed -n "s/^host: //p")
    RUSTFLAGS="-C target-feature=+crt-static" cargo test --target "${host}" --offline --locked -j 6 -p nd-manager --test "${TEST}" --no-run --message-format=json
  ' | sed -n 's/.*"name":"'"${test}"'".*"executable":"\/target\/\([^"]*\)".*/\1/p')
[ -n "${binary}" ] || { echo "cannot build the test binary" >&2; exit 1; }
echo "${target}/${binary}"
