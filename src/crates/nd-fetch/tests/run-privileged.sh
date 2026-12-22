#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs the privileged tests as root in a throwaway container without a network.
#
# usage: run-privileged.sh [IMAGE]
#   IMAGE  defaults to debian:13; it needs setpriv and prlimit

set -euo pipefail

image=${1:-debian:13}
cd "$(dirname "$0")/.."

built=$(cargo test --offline -p nd-fetch --test privileged --no-run --message-format=json 2>/dev/null)
executable() { sed -n "s/.*\"name\":\"$1\".*\"executable\":\"\([^\"]*\)\".*/\1/p" <<<"${built}" | tail -1; }
test_binary=$(executable privileged)
# The test knows its path.
program=$(executable nd-fetch)
[ -x "${test_binary}" ] && [ -x "${program}" ] || { echo "cannot build the test binary" >&2; exit 1; }

# A client that is killed, as by timeout, leaves its container running.
name="nd-fetch-privileged-$$"
trap 'docker rm -f "${name}" >/dev/null 2>&1 || true' EXIT
trap 'exit 1' INT TERM

# The test looks into processes of another user, which needs SYS_PTRACE.
docker run --rm --init --name "${name}" --network=none --memory=1g --pids-limit=256 --cap-add=SYS_PTRACE \
  --tmpfs /work:exec,suid,mode=0755 --tmpfs /small:size=2m,mode=0755 \
  -v "${test_binary}:/privileged:ro" -v "${program}:${program}:ro" "${image}" /privileged &
# In the background, so a signal runs the trap at once.
wait $!
