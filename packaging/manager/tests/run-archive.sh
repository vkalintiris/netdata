#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Installs, updates and removes the archive in throwaway containers, each case in one of its own.
#
# usage: run-archive.sh PACKAGES NEWER IMAGE [CASE...]
#   PACKAGES  the directory with archive/ that make-packages.sh filled
#   NEWER     the same for a newer version
#   IMAGE     a TAG of prepare-image.sh or prepare-archive-image.sh. Its service manager runs, except in the cases that need
#             a system without one
#   CASE      runs only these. 'list' prints all for this image
#
# MANAGER names the static test binary of nd-manager, for which PACKAGES and NEWER must be made with test-programs.sh.
# KICKSTART names a kickstart.sh other than that of this tree.
# STRIDE=1 interrupts at each command, not at each third one.
# REAL and STATIC are as for run-package.sh. With REAL, the only cases are 'real-fresh', 'real-static' and 'real-updater',
# and the last two need STATIC.

set -euo pipefail

usage="usage: run-archive.sh PACKAGES NEWER IMAGE [CASE...]"
packages=$(realpath "${1:?${usage}}")
newer=$(realpath "${2:?${usage}}")
image=${3:?${usage}}
shift 3
tests=$(realpath "$(dirname "$0")")
kickstart=$(realpath "${KICKSTART:-${tests}/../../installer/kickstart.sh}")
manager=$(realpath "${MANAGER:?names the static test binary of nd-manager}")

case $(docker image inspect -f '{{.Config.Cmd}}' "${image}") in
  *systemd*) init=systemd ;;
  *) init=other ;;
esac
# In a container too, because this loads the cases.
ask() { docker run --rm --pull=never --network=none --memory=512m -v "${tests}:/tests:ro" --entrypoint bash "${image}" /tests/archive-checks.sh "$@"; }

if [ $# -eq 0 ] || [ "$1" = list ]; then
  mapfile -t cases < <(ask list "${init}" "${REAL:+real}")
  [ $# -eq 0 ] || { printf '%s\n' "${cases[@]}" && exit; }
else
  cases=("$@")
fi

[ ${#cases[@]} -gt 0 ] || { echo "there are no cases for this image" >&2; exit 1; }

container="netdata-archive-$$"
trap 'docker rm -fv "${container}" >/dev/null 2>&1 || true' EXIT
trap 'exit 1' INT TERM

options=(--pull=never --network=none --memory=2g --memory-swap=2g --pids-limit=4000 --tmpfs "/run:exec,mode=0755"
  -e DISABLE_TELEMETRY=1 -e "STRIDE=${STRIDE:-3}"
  -v "${tests}:/tests:ro" -v "${packages}/archive:/packages/new:ro" -v "${newer}/archive:/packages/newer:ro"
  -v "${manager}:/nd-manager:ro" -v "${kickstart}:/kickstart.sh:ro")
for format in deb rpm; do
  [ ! -d "${packages}/${format}" ] || options+=(-v "${packages}/${format}:/packages/${format}:ro")
done
[ -z "${REAL:-}" ] || options+=(-v "$(realpath "${REAL}"):/real:ro")
[ -z "${STATIC:-}" ] || options+=(-v "$(realpath "${STATIC}"):/static.run:ro")
# As in run-package.sh: what a service manager and an Agent need, without --privileged. The Agent must not reach eBPF in the
# kernel of the host.
booted=(--cgroupns private --security-opt "seccomp=${tests}/seccomp.json" --security-opt apparmor=unconfined
  --security-opt writable-cgroups=true --cap-add SYS_ADMIN --cap-add SYS_PTRACE --cap-add DAC_READ_SEARCH)

failed=()
skipped=0
for name in "${cases[@]}"; do
  how=("${booted[@]}")
  command=()
  from=${image}
  needs=$(ask needs "${name}")
  if [ "${needs}" = old ] && ! docker image inspect "${image}-old" > /dev/null 2>&1; then
    echo "${name}: not tested, because there is no image ${image}-old"
    skipped=$((skipped + 1))
    continue
  fi
  case ${needs} in
    nothing)
      how+=(--init)
      command=(sleep 3600)
      ;;
    old) from=${image}-old ;;
  esac
  docker run -d --name "${container}" "${options[@]}" "${how[@]}" "${from}" "${command[@]}" > /dev/null
  while true; do
    # In the background, so a signal runs the trap at once.
    timeout 1500 docker exec "${container}" bash /tests/archive-checks.sh run "${name}" &
    status=0
    wait $! || status=$?
    [ "${status}" -eq 75 ] || break
    # As a loss of power.
    docker kill "${container}" > /dev/null
    docker start "${container}" > /dev/null
  done
  case ${status} in 0) ;; 76) skipped=$((skipped + 1)) ;; *) failed+=("${name}") ;; esac
  # Many of them at a time use up fs.inotify.max_user_instances of the host, and then systemd ends at its start.
  [ "$(docker container inspect -f '{{.State.Running}}' "${container}")" = true ] || docker logs --tail 5 "${container}"
  docker rm -fv "${container}" > /dev/null
done

echo "${image}: $((${#cases[@]} - ${#failed[@]} - skipped)) of ${#cases[@]} cases passed, ${skipped} not tested${failed[*]:+, failed: ${failed[*]}}"
[ ${#failed[@]} -eq 0 ]
