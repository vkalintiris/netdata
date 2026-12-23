#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Builds nd-build-release from this checkout. Each job makes its own, so that no job has to trust a program of another.
#
# usage: make-tool.sh OUT
#   OUT  the file for the program

set -euo pipefail
. "$(dirname "$0")/lib.sh"

out=$(realpath -m "${1:?usage: make-tool.sh OUT}")
crates=$(realpath "$(dirname "$0")/../../../src/crates")
target=${CARGO_TARGET_DIR:-${crates}/target}
if [ -n "${GITHUB_ACTIONS:-}" ]; then
  # The runners have some version of Rust, which changes. This one is what the workspace promises to build with.
  RUSTUP_TOOLCHAIN=$(sed -n 's/^rust-version = "\(.*\)"$/\1/p' "${crates}/Cargo.toml")
  [ -n "${RUSTUP_TOOLCHAIN}" ] || fail "rust-version not found in ${crates}/Cargo.toml"
  export RUSTUP_TOOLCHAIN
  rustup toolchain install "${RUSTUP_TOOLCHAIN}" --profile minimal
fi
cargo build --release --locked --manifest-path "${crates}/Cargo.toml" -p nd-release --features builder --bin nd-build-release
install -D -m 0755 "${target}/release/nd-build-release" "${out}"
