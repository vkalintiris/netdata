#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Builds the DEB, the RPM and the archive for other systems from finished programs.
#
# usage: make-packages.sh PROGRAMS VERSION OUT [IMAGE]
#   PROGRAMS  the directory that make-programs.sh filled
#   VERSION   the one that nd-manager was built with
#   OUT       gets deb/, rpm/ and archive/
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

rm -rf "${out}/deb" "${out}/rpm" "${out}/archive"
mkdir "${out}/deb" "${out}/rpm" "${out}/archive"
docker run --rm --network=none --memory=2g -e SOURCE_DATE_EPOCH="${epoch}" -e VERSION="${version}" -e ARCH="${ARCH:-}" \
  -e OWNER="$(id -u):$(id -g)" -v "${repo}/packaging:/repo/packaging:ro" -v "${repo}/system:/repo/system:ro" \
  -v "${programs}:/finished:ro" -v "${out}:/out" "${image}" bash -euc '
    umask 022
    # rpm keeps the times of files that are older than SOURCE_DATE_EPOCH, and those of a checkout mean nothing.
    mkdir -p /src/packaging/cmake/pkg-files /src/packaging/installer /programs
    cp -r /repo/packaging/manager /repo/packaging/makeself /src/packaging/
    cp /repo/packaging/cmake/pkg-files/copyright /src/packaging/cmake/pkg-files/
    cp /repo/packaging/installer/netdata-uninstaller.sh /src/packaging/installer/
    cp -r /repo/system /src/
    cp /finished/nd-manager /programs/
    find /src /programs -exec touch -d "@${SOURCE_DATE_EPOCH}" {} +
    ARCH=${ARCH:-$(uname -m)}
    for format in DEB RPM ARCHIVE; do
      cmake -S /src/packaging/manager -B "/build/${format}" -DFORMAT="${format}" -DNETDATA_VERSION="${VERSION}" \
        -DPROGRAMS=/programs -DARCH="${ARCH}" > /build.log || { cat /build.log; exit 1; }
      [ "${format}" != ARCHIVE ] || break
      (cd "/build/${format}" && cpack > /cpack.log 2>&1) || { cat /cpack.log; exit 1; }
      [ "${format}" != DEB ] || (cd /build/DEB && cpack --config CPackDemRuntime.cmake > /cpack.log 2>&1) ||
        { cat /cpack.log; exit 1; }
      install -m 0644 -o "${OWNER%:*}" -g "${OWNER#*:}" "/build/${format}"/packages/*."${format,,}" "/out/${format,,}/"
    done

    mkdir -p /archive/services
    DESTDIR=/archive/tree cmake --install /build/ARCHIVE --prefix / --component netdata > /build.log || { cat /build.log; exit 1; }
    cp /src/packaging/manager/archive/{init.d,openrc,runit,dinit} /archive/services/
    cd /archive/tree
    {
      echo "version ${VERSION}"
      echo "arch ${ARCH}"
      # Of the directories, only those for files of the user. The others come and go with their files.
      find . -mindepth 1 \( -type d -empty -o ! -type d \) -printf "%y %m %P\n" | LC_ALL=C sort -k 3 | while read -r kind mode path; do
        case "${kind}:${path}" in
          l:*) echo "link - $(readlink "${path}") /${path}" ;;
          d:*) echo "dir 0${mode} - /${path}" ;;
          f:etc/logrotate.d/*) echo "conf 0${mode} $(sha256sum < "${path}" | cut -d " " -f 1) /${path}" ;;
          f:*) echo "file 0${mode} $(sha256sum < "${path}" | cut -d " " -f 1) /${path}" ;;
          *) echo "what is ${path}?" >&2; exit 1 ;;
        esac
      done
    } > ../files
    cd /
    find /archive -exec touch -h -d "@${SOURCE_DATE_EPOCH}" {} +
    makeself=/src/packaging/makeself
    name=netdata-${ARCH}-${VERSION}.gz.run
    # Name and options are those of the static installer. sh, because /tmp may forbid programs.
    sed "s|NETDATA_VERSION|${VERSION}|g" "${makeself}/makeself.lsm" > /makeself.lsm
    "${makeself}/makeself.sh" --gzip --complevel "9 -n" --needroot --nox11 --tar-quietly \
      --tar-extra "--owner=0 --group=0 --numeric-owner" --packaging-date "$(date -u -d "@${SOURCE_DATE_EPOCH}")" \
      --header "${makeself}/makeself-header.sh" --lsm /makeself.lsm --license /src/packaging/manager/archive/help.txt \
      --help-header /src/packaging/manager/archive/help.txt \
      /archive "/${name}" "Netdata ${VERSION}" sh ./tree/usr/share/netdata-manager/install.sh > /build.log 2>&1 ||
      { cat /build.log; exit 1; }
    install -m 0755 -o "${OWNER%:*}" -g "${OWNER#*:}" "/${name}" /out/archive/
  '
ls "${out}/deb" "${out}/rpm" "${out}/archive"
