#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Builds the DEB and the RPM from finished programs.
#
# usage: make-packages.sh PROGRAMS VERSION OUT [IMAGE]
#   PROGRAMS  the directory that make-programs.sh filled
#   VERSION   the one that nd-manager was built with
#   OUT       gets deb/ and rpm/
#   IMAGE     has CMake and rpmbuild, by default netdata/package-builders:rockylinux9-v2. The packages are for all
#             distributions, so this is only a tool
#
# ARCH is the processor of the programs, by default that of the image. The same input gives the same packages, byte for
# byte, if SOURCE_DATE_EPOCH is the same: by default it is the time of the last commit.

set -euo pipefail

usage="usage: make-packages.sh PROGRAMS VERSION OUT [IMAGE]"
programs=$(realpath "${1:?${usage}}")
version=${2:?${usage}}
mkdir -p "${3:?${usage}}"
out=$(realpath "$3")
image=${4:-netdata/package-builders:rockylinux9-v2}
repo=$(realpath "$(dirname "$0")/../..")
epoch=${SOURCE_DATE_EPOCH:-$(git -C "${repo}" log -1 --format=%ct)}

rm -rf "${out}/deb" "${out}/rpm"
mkdir "${out}/deb" "${out}/rpm"
docker run --rm --network=none --memory=2g -e SOURCE_DATE_EPOCH="${epoch}" -e VERSION="${version}" -e ARCH="${ARCH:-}" \
  -e OWNER="$(id -u):$(id -g)" -v "${repo}/packaging:/repo/packaging:ro" -v "${repo}/system:/repo/system:ro" \
  -v "${programs}:/finished:ro" -v "${out}:/out" "${image}" bash -euc '
    umask 022
    # rpm keeps the times of files that are older than SOURCE_DATE_EPOCH, and those of a checkout mean nothing.
    mkdir -p /src/packaging/cmake/pkg-files /programs
    cp -r /repo/packaging/manager /src/packaging/
    cp /repo/packaging/cmake/pkg-files/copyright /src/packaging/cmake/pkg-files/
    cp -r /repo/system /src/
    cp /finished/nd-manager /programs/
    find /src /programs -exec touch -d "@${SOURCE_DATE_EPOCH}" {} +
    for format in DEB RPM; do
      cmake -S /src/packaging/manager -B "/build/${format}" -DFORMAT="${format}" -DNETDATA_VERSION="${VERSION}" \
        -DPROGRAMS=/programs -DARCH="${ARCH:-$(uname -m)}" > /build.log || { cat /build.log; exit 1; }
      (cd "/build/${format}" && cpack > /cpack.log 2>&1) || { cat /cpack.log; exit 1; }
      install -m 0644 -o "${OWNER%:*}" -g "${OWNER#*:}" "/build/${format}"/packages/*."${format,,}" "/out/${format,,}/"
    done
  '
ls "${out}/deb" "${out}/rpm"
