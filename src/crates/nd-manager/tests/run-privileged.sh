#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs the privileged tests as root in a throwaway container.
#
# usage: run-privileged.sh DIR [IMAGE]
#   DIR    holds an apps.plugin, apps_groups.conf and ndsudo from a static build of this tree
#   IMAGE  defaults to debian:13
#
# TEST_BINARY names a test binary that is already built, such as the one of static-test-binary.sh, for images with an older C
# library than this host's.

set -euo pipefail

plugins=$(realpath "${1:?usage: run-privileged.sh DIR [IMAGE]}")
image=${2:-debian:13}
test_binary=${TEST_BINARY:-}
[ -z "${test_binary}" ] || test_binary=$(realpath "${test_binary}")
cd "$(dirname "$0")/.."
installer=$(realpath ../../../packaging/installer/functions.sh)

if [ -z "${test_binary}" ]; then
  test_binary=$(cargo test --offline -p nd-manager --test privileged --no-run --message-format=json 2>/dev/null |
    sed -n 's/.*"name":"privileged".*"executable":"\([^"]*\)".*/\1/p')
fi
[ -x "${test_binary}" ] || { echo "cannot build the test binary" >&2; exit 1; }

# A client that is killed, as by timeout, leaves its container running.
container="nd-manager-test-$$"
locked="${container}-locked"
trap 'docker rm -f "${container}" >/dev/null 2>&1 || true; docker volume rm "${locked}" >/dev/null 2>&1 || true' EXIT
trap 'exit 1' INT TERM

docker run --rm --network=none -v "${locked}:/locked" "${image}" sh -c 'umask 077 && echo > /locked/netdata.conf'

run() { # MODES [DOCKER OPTION...]
  local modes=$1
  shift
  docker run --rm --init --name "${container}" --network=none --memory=1g \
    --cap-add=SYS_PTRACE --cap-add=DAC_READ_SEARCH --cap-add=SYS_RAWIO "$@" \
    -v /srv/taken/lib -v /srv/taken/lib/volume --tmpfs /srv/taken/lib/tmpfs \
    -v "${locked}:/srv/locked:ro" \
    -v "${test_binary}:/src/privileged:ro" -v "${plugins}:/src/plugins:ro" \
    -v "${installer}:/src/functions.sh:ro" -e MODES="${modes}" \
    "${image}" sh -uc '
      set -e
      # Where a build for /opt/netdata looks for it, and one for a release.
      for conf in /opt/netdata/usr/lib/netdata/conf.d /usr/lib/netdata/conf.d; do
        mkdir -p "${conf}"
        cp /src/plugins/apps_groups.conf "${conf}/"
      done
      mkdir -p /opt/t
      install -m 0755 /src/privileged /src/plugins/apps.plugin /src/plugins/ndsudo /src/functions.sh /opt/t/
      printf "#!/bin/sh\necho fake nvme uid \$(id -u) args \$*\n" > /usr/sbin/nvme
      chmod 0755 /usr/sbin/nvme
      set +e
      failed=0
      for mode in ${MODES}; do
        /opt/t/privileged driver "${mode}" || { echo "FAIL driver ${mode}"; failed=1; }
      done
      exit "${failed}"
    ' &
  # In the background, so a signal runs the trap at once.
  wait $!
}

failed=0
run "checks dies stops slow killed powerless traced state files settings paths own-user" || failed=1
# Answers prctl(PR_CAP_AMBIENT) with EINVAL, as Linux before 4.3 does.
run "old-kernel" --security-opt "seccomp=${PWD}/tests/old-kernel.json" || failed=1
exit "${failed}"
