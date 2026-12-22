#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later

set -x
set -e

LC_ALL=C
umask 002

# -----------------------------------------------------------------------------
# prepare the environment for the jobs

# installation directory
export NETDATA_INSTALL_PATH="${1-/opt/netdata}"
# For a release only a place to collect the files, which must not appear in any of them.
[ -z "${NETDATA_RELEASE_TREE:-}" ] || export NETDATA_INSTALL_PATH="/netdata-release"

# our source directory
NETDATA_MAKESELF_PATH="$(
    self=${0}
    while [ -L "${self}" ]
    do
        cd "${self%/*}" || exit 1
        self=$(readlink "${self}")
    done
    cd "${self%/*}" || exit 1
    pwd -P
)"
export NETDATA_MAKESELF_PATH

# netdata source directory
NETDATA_SOURCE_PATH="$(
    cd "${NETDATA_MAKESELF_PATH}/../.." || exit 1
    pwd -P
)"
export NETDATA_SOURCE_PATH

# make sure ${NULL} is empty
export NULL=

# -----------------------------------------------------------------------------

cd "${NETDATA_MAKESELF_PATH}" || exit 1

# shellcheck source=packaging/makeself/functions.sh
. ./functions.sh "${@}" || exit 1

for x in jobs/*.sh; do
  if [ -n "${NETDATA_RELEASE_TREE:-}" ]; then
    # These make the installer, or start the Agent from /opt/netdata.
    case "${x}" in
      jobs/7[12]-* | jobs/81-* | jobs/89-* | jobs/90-* | jobs/9[789]-*) continue ;;
    esac
  fi
  progress "running ${x}"
  "${x}" "${NETDATA_INSTALL_PATH}"
done

if [ -n "${NETDATA_RELEASE_TREE:-}" ]; then
  tree="${NETDATA_SOURCE_PATH}/artifacts/release-tree-${BUILDARCH}"
  progress "Making ${tree}"
  rm -rf "${tree}"
  "${NETDATA_SOURCE_PATH}/packaging/oci/release-tree.sh" "${NETDATA_INSTALL_PATH}" \
    "${NETDATA_SOURCE_PATH}/src/crates/nd-manager/policy.json" "${tree}"
  chown -R "$(stat -c '%u:%g' "${NETDATA_SOURCE_PATH}")" "${NETDATA_SOURCE_PATH}/artifacts"
fi

echo >&2 "All jobs for static packaging done successfully."
exit 0
