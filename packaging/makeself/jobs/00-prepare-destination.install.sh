#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later

# shellcheck source=packaging/makeself/functions.sh
. "$(dirname "${0}")/../functions.sh" "${@}" || exit 1

# shellcheck disable=SC2015
[ "${GITHUB_ACTIONS}" = "true" ] && echo "::group::Preparing install path" || true

[ -d "${NETDATA_INSTALL_PATH}.old" ] && run rm -rf "${NETDATA_INSTALL_PATH}.old"
[ -d "${NETDATA_INSTALL_PATH}" ] && run mv -f "${NETDATA_INSTALL_PATH}" "${NETDATA_INSTALL_PATH}.old"

# Scope the executable tree's creation policy; later build jobs retain their mask.
(
    umask 022
    run mkdir -p "${NETDATA_INSTALL_PATH}/bin" "${NETDATA_INSTALL_PATH}/usr"
)
# A release keeps bin and usr/sbin apart.
if [ -z "${NETDATA_RELEASE_TREE:-}" ]; then
  run cd "${NETDATA_INSTALL_PATH}" || exit 1
  run ln -s bin sbin
  run cd "${NETDATA_INSTALL_PATH}/usr" || exit 1
  run ln -s ../bin bin
  run ln -s ../sbin sbin
  run ln -s . local
fi

# shellcheck disable=SC2015
[ "${GITHUB_ACTIONS}" = "true" ] && echo "::endgroup::" || true
