#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs the systemd unit with the real nd-manager and the real Agent in a throwaway container, and checks what
# plugins.d of the Agent makes of the manager: see service-checks.sh.
#
# usage: run-service.sh AGENT MANAGER IMAGE
#   AGENT    a build directory with netdata, apps.plugin and slabinfo.plugin, configured with the prefix /opt/netdata
#   MANAGER  the nd-manager binary
#   IMAGE    has systemd as its init, curl, and the libraries that this netdata needs
#
# The container gets the capabilities of the unit and no others. Never run systemd with --privileged: it changes the
# kernel settings of the host.

set -euo pipefail

agent=$(realpath "${1:?usage: run-service.sh AGENT MANAGER IMAGE}")
manager=$(realpath "${2:?usage: run-service.sh AGENT MANAGER IMAGE}")
image=${3:?usage: run-service.sh AGENT MANAGER IMAGE}
tests=$(realpath "$(dirname "$0")")
repo=$(realpath "${tests}/../../../..")
unit=${UNIT:-${repo}/system/systemd/netdata.service.nd-manager.in}

caps=()
for cap in $(sed -n 's/^CapabilityBoundingSet=//p' "${unit}"); do
  caps+=("--cap-add=${cap#CAP_}")
done

container="nd-manager-service-$$"
trap 'docker rm -f "${container}" >/dev/null 2>&1 || true' EXIT
trap 'exit 1' INT TERM

# systemd gives the unit 15 % of the limit of processes. The Agent alone needs more than 100.
docker run -d --name "${container}" --network=none --memory=1g --pids-limit=4000 "${caps[@]}" \
  --cgroupns private --security-opt seccomp=unconfined --security-opt apparmor=unconfined \
  --security-opt writable-cgroups=true \
  -v "${agent}:/src/agent:ro" -v "${manager}:/src/nd-manager:ro" -v "${tests}:/src/tests:ro" \
  -v "${unit}:/src/unit:ro" -v "${tests}/../policy.json:/src/policy.json:ro" \
  -v "${repo}/src/collectors/apps.plugin/apps_groups.conf:/src/apps_groups.conf:ro" \
  "${image}" >/dev/null
docker exec "${container}" bash /src/tests/service-checks.sh &
# In the background, so a signal runs the trap at once.
wait $!
