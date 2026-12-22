#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs the privileged tests as root in a throwaway container.
#
# usage: run-privileged.sh DIR [IMAGE]
#   DIR    holds an apps.plugin, apps_groups.conf and ndsudo from a static build
#   IMAGE  defaults to debian:13

set -euo pipefail

plugins=$(realpath "${1:?usage: run-privileged.sh DIR [IMAGE]}")
image=${2:-debian:13}
cd "$(dirname "$0")/.."

test_binary=$(cargo test --offline -p nd-manager --test privileged --no-run --message-format=json 2>/dev/null |
  sed -n 's/.*"name":"privileged".*"executable":"\([^"]*\)".*/\1/p')
[ -x "${test_binary}" ] || { echo "cannot build the test binary" >&2; exit 1; }

docker run --rm --init --network=none --memory=1g \
  --cap-add=SYS_PTRACE --cap-add=DAC_READ_SEARCH --cap-add=SYS_RAWIO \
  -v "${test_binary}:/src/privileged:ro" -v "${plugins}:/src/plugins:ro" \
  "${image}" sh -euc '
    conf=/opt/netdata/usr/lib/netdata/conf.d
    mkdir -p /opt/t "${conf}"
    cp /src/plugins/apps_groups.conf "${conf}/"
    install -m 0755 /src/privileged /src/plugins/apps.plugin /src/plugins/ndsudo /opt/t/
    printf "#!/bin/sh\necho fake nvme uid \$(id -u) args \$*\n" > /usr/sbin/nvme
    chmod 0755 /usr/sbin/nvme
    /opt/t/privileged driver checks
    /opt/t/privileged driver dies
  '
