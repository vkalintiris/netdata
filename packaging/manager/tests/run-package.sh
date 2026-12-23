#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Installs, upgrades and removes the packages in throwaway containers, each case in one of its own.
#
# usage: run-package.sh PACKAGES NEWER IMAGE [CASE...]
#   PACKAGES  the directory with deb/ and rpm/ that make-packages.sh filled
#   NEWER     the same for a newer version
#   IMAGE     a TAG of prepare-image.sh
#   CASE      runs only these. 'list' prints all
#
# REAL names a directory with two releases, layout-0 and layout-1, and with 'manager', the static test binary of
# nd-manager, and the files that this one reads in /opt/t: key, fingerprint, version, times and programs. PACKAGES and
# NEWER must then have a script as nd-manager that runs '/manager nd-manager "$@"'. The only case is 'releases'.

set -euo pipefail

usage="usage: run-package.sh PACKAGES NEWER IMAGE [CASE...]"
packages=$(realpath "${1:?${usage}}")
newer=$(realpath "${2:?${usage}}")
image=${3:?${usage}}
shift 3
tests=$(realpath "$(dirname "$0")")

if docker run --rm --network=none --entrypoint sh "${image}" -c 'command -v dpkg' > /dev/null; then format=deb; else format=rpm; fi
if [ $# -eq 0 ]; then
  if [ -n "${REAL:-}" ]; then cases=(releases); else mapfile -t cases < <(bash "${tests}/package-checks.sh" list "${format}"); fi
elif [ "$1" = list ]; then
  exec bash "${tests}/package-checks.sh" list "${format}"
else
  cases=("$@")
fi
if [ $# -eq 0 ] && ! docker image inspect "${image}-distribution" > /dev/null 2>&1; then
  mapfile -t cases < <(printf '%s\n' "${cases[@]}" | grep -vx distribution)
fi

container="netdata-package-$$"
trap 'docker rm -fv "${container}" >/dev/null 2>&1 || true' EXIT
trap 'exit 1' INT TERM

options=(--network=none --memory=2g --memory-swap=2g --pids-limit=4000 -e DISABLE_TELEMETRY=1 -v "${tests}:/tests:ro"
  -v "${packages}/${format}:/packages/new:ro" -v "${newer}/${format}:/packages/newer:ro")
[ -z "${REAL:-}" ] || options+=(-v "$(realpath "${REAL}"):/real:ro" -v "$(realpath "${REAL}")/manager:/manager:ro")
# What systemd and an Agent need, without --privileged. The Agent must not reach eBPF in the kernel of the host.
systemd=(--cgroupns private --security-opt "seccomp=${tests}/seccomp.json" --security-opt apparmor=unconfined
  --security-opt writable-cgroups=true --cap-add SYS_ADMIN --cap-add SYS_PTRACE --cap-add DAC_READ_SEARCH)

failed=()
for name in "${cases[@]}"; do
  from=${image}
  how=("${systemd[@]}")
  command=()
  case $(bash "${tests}/package-checks.sh" needs "${name}") in
    old) from=${image}-old ;;
    distribution) from=${image}-distribution ;;
    nothing | old-nothing)
      [ "$(bash "${tests}/package-checks.sh" needs "${name}")" = nothing ] || from=${image}-old
      how=(--init)
      command=(sleep 3600)
      ;;
  esac
  docker run -d --name "${container}" "${options[@]}" "${how[@]}" "${from}" "${command[@]}" > /dev/null
  # In the background, so a signal runs the trap at once.
  timeout 900 docker exec "${container}" bash /tests/package-checks.sh run "${name}" &
  wait $! || failed+=("${name}")
  docker rm -fv "${container}" > /dev/null
done

echo "${image}: $((${#cases[@]} - ${#failed[@]})) of ${#cases[@]} cases passed${failed[*]:+, failed: ${failed[*]}}"
[ ${#failed[@]} -eq 0 ]
