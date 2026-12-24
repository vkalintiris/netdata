#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Installs Rust for the user that runs this, with rustup and in the version that the workspace promises to build with. From
# version 3 on, netdata-installer.sh needs it on Linux to build nd-manager, and looks for it in ~/.cargo/bin.

set -eu

version=$(sed -n 's/^rust-version = "\(.*\)"$/\1/p' "$(dirname "$0")/../../src/crates/Cargo.toml")
[ -n "${version}" ] || { echo "rust-version not found in src/crates/Cargo.toml" >&2; exit 1; }

script=$(mktemp)
trap 'rm -f "${script}"' EXIT
curl --proto '=https' --fail --silent --show-error --location --retry 5 --output "${script}" https://sh.rustup.rs
sh "${script}" -y --profile minimal --no-modify-path --default-toolchain "${version}"
