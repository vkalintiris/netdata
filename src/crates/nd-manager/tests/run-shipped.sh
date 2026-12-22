#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs tests/shipped.rs, which proves the shipped policy with the real programs, in a throwaway virtual machine. The
# eBPF plugins load programs into the kernel, so nothing of this belongs on a host or in a container.
#
# usage: run-shipped.sh TREE BINARIES PROGRAM... -- SSH...
#   TREE      the tree of a release: see packaging/oci/README.md
#   BINARIES  a directory with nd-manager and shipped, built static so they run on any distribution
#   PROGRAM   names of the policy, or none for all those that have a check
#   SSH       the command that runs its last argument as a shell command in the machine, with sudo without a password
#
# The machine should have: a disk behind AHCI and an NVMe disk, both empty; an IPMI BMC, such as QEMU's; and the tools
# that prepare-shipped.sh sets up. What is missing shows as programs or tools that deliver nothing.

set -euo pipefail

usage="usage: run-shipped.sh TREE BINARIES PROGRAM... -- SSH..."
tree=$(realpath "${1:?${usage}}")
binaries=$(realpath "${2:?${usage}}")
shift 2
programs=()
while [ "${1:?${usage}}" != "--" ]; do
  programs+=("$1")
  shift
done
shift
[ ${#programs[@]} -gt 0 ] || programs=(
  apps.plugin debugfs.plugin slabinfo.plugin perf.plugin systemd-journal.plugin network-viewer.plugin nfacct.plugin
  ipmi.plugin wmi.plugin go.d.plugin local-listeners ndsudo otelcol.plugin netdata-otelcol cgroup-network ebpf.plugin
  ebpf-go.plugin
)
tests=$(realpath "$(dirname "$0")")

tar -cf - --transform "s,^$(basename "${tree}")/,tree/," -C "${binaries}" nd-manager shipped -C "${tests}" prepare-shipped.sh \
  -C "$(dirname "${tree}")" "$(basename "${tree}")/" |
  "$@" 'sudo sh -c "rm -rf /srv/nd-in && mkdir -p /srv/nd-in && tar -xf - -C /srv/nd-in"'
"$@" 'sudo bash /srv/nd-in/prepare-shipped.sh /srv/nd-in/tree /srv/nd-in'
"$@" "sudo /srv/nd/release/usr/sbin/netdata driver /srv/nd/release ${programs[*]}"
