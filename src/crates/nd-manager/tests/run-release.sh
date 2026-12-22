#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs the real Agent from releases of a store under the real nd-manager, in throwaway containers, and checks that it
# finds everything in the release and writes nothing there: see release-checks.sh.
#
# usage: run-release.sh TREE MANAGER IMAGE...
#   TREE     the tree of a release: see packaging/oci/README.md
#   MANAGER  a static nd-manager
#   IMAGE    anything with a shell. One that has systemd as its init runs the unit
#
# By default the two releases of the store are copies of TREE. To use releases that were really installed, set STORE to a
# directory whose 'releases' is a store with the older of two releases active, and STORE_TOOL to a program that takes the
# arguments: RELEASES install-second|rollback|verify
#
# The containers get the capabilities of the unit, or without systemd those of Docker and two more, which the
# documentation asks for. Never run systemd with --privileged: it changes the kernel settings of the host.

set -euo pipefail

usage="usage: run-release.sh TREE MANAGER IMAGE..."
tree=$(realpath "${1:?${usage}}")
manager=$(realpath "${2:?${usage}}")
shift 2
: "${1:?${usage}}"
tests=$(realpath "$(dirname "$0")")
unit=$(realpath "${tests}/../../../../system/systemd/netdata.service.nd-manager.in")

mounts=(-v "${tree}:/src/tree:ro" -v "${manager}:/src/nd-manager:ro" -v "${tests}:/src/tests:ro" -v "${unit}:/src/unit:ro")
if [ -n "${STORE:-}" ]; then
  mounts+=(-v "$(realpath "${STORE}"):/opt/store" -v "$(realpath "${STORE_TOOL:?}"):/src/store-tool:ro")
fi

unit_caps=()
for cap in $(sed -n 's/^CapabilityBoundingSet=//p' "${unit}"); do
  unit_caps+=("--cap-add=${cap#CAP_}")
done

container="nd-manager-release-$$"
trap 'docker rm -fv "${container}" >/dev/null 2>&1 || true' EXIT
trap 'exit 1' INT TERM

failed=0
for image in "$@"; do
  echo "== ${image}"
  if docker image inspect --format '{{.Config.Entrypoint}} {{.Config.Cmd}}' "${image}" | grep -q 'systemd\|/init'; then
    options=("${unit_caps[@]}" --cgroupns private --security-opt seccomp=unconfined
      --security-opt apparmor=unconfined --security-opt writable-cgroups=true)
    command=()
  else
    options=(--init --cap-add=SYS_PTRACE --cap-add=DAC_READ_SEARCH)
    command=(sleep 3600)
  fi
  # systemd gives the unit 15 % of the limit of processes, and the Agent with its plugins needs more than 150.
  docker run -d --name "${container}" --network=none --memory=2g --memory-swap=2g --pids-limit=4000 \
    "${options[@]}" "${mounts[@]}" "${image}" "${command[@]}" >/dev/null
  # Some of these systems have no bash of their own. In the background, so a signal runs the trap at once.
  docker exec "${container}" /src/tree/bin/bash /src/tests/release-checks.sh &
  wait $! || failed=$((failed + 1))
  docker rm -fv "${container}" >/dev/null
done
[ ${failed} -eq 0 ]
