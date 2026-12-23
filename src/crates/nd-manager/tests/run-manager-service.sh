#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs 'nd-manager run' as the systemd unit in a throwaway container, with the test binary and the releases of
# run-manager.sh, and checks what systemd makes of updates and failures: see manager-service-checks.sh.
#
# usage: run-manager-service.sh TEST_BINARY IMAGE
#   IMAGE  has systemd as its init
#
# The container gets the capabilities of the unit and no others. Never run systemd with --privileged: it changes the
# kernel settings of the host.

set -euo pipefail

binary=$(realpath "${1:?usage: run-manager-service.sh TEST_BINARY IMAGE}")
image=${2:?usage: run-manager-service.sh TEST_BINARY IMAGE}
tests=$(realpath "$(dirname "$0")")
unit=$(realpath "${tests}/../../../../system/systemd/netdata.service.nd-manager.in")

caps=()
for cap in $(sed -n 's/^CapabilityBoundingSet=//p' "${unit}"); do
  caps+=("--cap-add=${cap#CAP_}")
done

container="nd-manager-commands-service-$$"
trap 'docker rm -fv "${container}" >/dev/null 2>&1 || true' EXIT
trap 'exit 1' INT TERM

docker run -d --name "${container}" --network=none --memory=1g --pids-limit=4000 "${caps[@]}" \
  --cgroupns private --security-opt seccomp=unconfined --security-opt apparmor=unconfined \
  --security-opt writable-cgroups=true --tmpfs /var/lib/netdata-manager:exec,mode=0755,size=200m \
  -v "${binary}:/manager:ro" -v "${tests}:/src/tests:ro" -v "${unit}:/src/unit:ro" "${image}" >/dev/null
docker exec "${container}" timeout 300 bash /src/tests/manager-service-checks.sh &
# In the background, so a signal runs the trap at once.
wait $!
