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
# MANAGER names the static test binary of nd-manager: see static-test-binary.sh with TEST=manager. PACKAGES and NEWER must
# then be those of test-programs.sh, which start this binary. It has a key and releases of its own. Without it, only the
# cases run that need no release.
#
# KICKSTART names a kickstart.sh other than that of this tree. The updater beside it is used too.
#
# REAL names a directory with two real releases, layout-0 and layout-1, and the files that the test binary reads in /opt/t:
# key, fingerprint, version, times and programs. The only case is then 'releases', and these if you name them: 'static',
# 'real-fresh', 'real-restore', 'real-settings', 'real-directory-user' and 'real-static-user'.
# STATIC names the installer of a real static Agent for the cases 'static' and 'real-static-user'.

set -euo pipefail

usage="usage: run-package.sh PACKAGES NEWER IMAGE [CASE...]"
packages=$(realpath "${1:?${usage}}")
newer=$(realpath "${2:?${usage}}")
image=${3:?${usage}}
shift 3
tests=$(realpath "$(dirname "$0")")
kickstart=$(realpath "${KICKSTART:-${tests}/../../installer/kickstart.sh}")

# In a container too, because this loads the cases.
ask() { docker run --rm --pull=never --network=none --memory=512m -v "${tests}:/tests:ro" --entrypoint bash "${image}" /tests/package-checks.sh "$@"; }

if docker run --rm --network=none --entrypoint sh "${image}" -c 'command -v dpkg' > /dev/null; then format=deb; else format=rpm; fi
if [ $# -eq 0 ]; then
  if [ -n "${REAL:-}" ]; then cases=(releases); else mapfile -t cases < <(ask list "${format}"); fi
elif [ "$1" = list ]; then
  ask list "${format}"
  exit
else
  cases=("$@")
fi
if [ $# -eq 0 ] && [ -z "${MANAGER:-}" ]; then
  mapfile -t cases < <(for name in "${cases[@]}"; do
    case $(ask needs "${name}") in clean | nothing) [ "${name}" = static ] || echo "${name}" ;; esac
  done)
fi
if [ $# -eq 0 ] && ! docker image inspect "${image}-distribution" > /dev/null 2>&1; then
  mapfile -t cases < <(printf '%s\n' "${cases[@]}" | grep -vx distribution)
fi

[ ${#cases[@]} -gt 0 ] || { echo "there are no cases for this image" >&2; exit 1; }

container="netdata-package-$$"
trap 'docker rm -fv "${container}" >/dev/null 2>&1 || true' EXIT
trap 'exit 1' INT TERM

options=(--network=none --memory=2g --memory-swap=2g --pids-limit=4000 -e DISABLE_TELEMETRY=1 -v "${tests}:/tests:ro"
  -v "${packages}/${format}:/packages/new:ro" -v "${newer}/${format}:/packages/newer:ro"
  -v "${kickstart}:/kickstart.sh:ro" -v "${kickstart%/*}/netdata-updater.sh:/netdata-updater.sh:ro")
[ -z "${MANAGER:-}" ] || options+=(-v "$(realpath "${MANAGER}"):/nd-manager:ro")
[ -z "${REAL:-}" ] || options+=(-v "$(realpath "${REAL}"):/real:ro")
[ -z "${STATIC:-}" ] || options+=(-v "$(realpath "${STATIC}"):/static.run:ro")
# What systemd and an Agent need, without --privileged. The Agent must not reach eBPF in the kernel of the host.
systemd=(--cgroupns private --security-opt "seccomp=${tests}/seccomp.json" --security-opt apparmor=unconfined
  --security-opt writable-cgroups=true --cap-add SYS_ADMIN --cap-add SYS_PTRACE --cap-add DAC_READ_SEARCH)

failed=()
untested=()
for name in "${cases[@]}"; do
  from=${image}
  how=("${systemd[@]}")
  command=()
  case $(ask needs "${name}") in
    old) from=${image}-old ;;
    distribution) from=${image}-distribution ;;
    nothing | old-nothing)
      [ "$(ask needs "${name}")" = nothing ] || from=${image}-old
      how=(--init)
      command=(sleep 3600)
      ;;
  esac
  if [[ ${name} = *dem-runtime ]]; then
    # The AppArmor that a container sees is that of the host, which nothing here may change.
    how+=(-v "${tests}/no-apparmor:/sys/module/apparmor/parameters/enabled:ro")
  fi
  docker run -d --name "${container}" "${options[@]}" "${how[@]}" "${from}" "${command[@]}" > /dev/null
  while true; do
    # In the background, so a signal runs the trap at once.
    timeout 900 docker exec "${container}" bash /tests/package-checks.sh run "${name}" &
    status=0
    wait $! || status=$?
    [ ${status} -eq 75 ] || break
    # As a loss of power. The end of systemd 239 would leave the file system read-only for the next start.
    docker kill "${container}" > /dev/null
    docker start "${container}" > /dev/null
  done
  case ${status} in 0) ;; 76) untested+=("${name}") ;; *) failed+=("${name}") ;; esac
  docker rm -fv "${container}" > /dev/null
done

echo "${image}: $((${#cases[@]} - ${#failed[@]} - ${#untested[@]})) of ${#cases[@]} cases passed${failed[*]:+, failed: ${failed[*]}}${untested[*]:+, not tested: ${untested[*]}}"
[ ${#failed[@]} -eq 0 ]
