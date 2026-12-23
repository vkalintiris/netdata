#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Gives a published release to the users of its channel. The last step, because systems then install it.
#
# usage: channel.sh VERSION DIGEST KEYS REPOSITORY STORAGE
#   DIGEST  as publish.sh reported it
#   KEYS, REPOSITORY, STORAGE  as for publish.sh

set -euo pipefail
. "$(dirname "$0")/lib.sh"

usage="usage: channel.sh VERSION DIGEST KEYS REPOSITORY STORAGE"
: "${5:?${usage}}"
version=$1 digest=$2 keys=$3 REPOSITORY=$4 STORAGE=$5
[ "${STORAGE}" != registry ] || STORAGE=
is_version "${version}" || fail "'${version}' is not a version"
is_digest "${digest}" || fail "'${digest}' is not a digest"
channel=$(channel_of "${version}")
make_scratch

# The packages of this version are out by now, and they need it.
get_document "${version}" "${scratch}/new" || fail "${version} is not published in ${REPOSITORY}"
[ "$(digest_of "${scratch}/new/index.json")" = "${digest}" ] || fail "${version} in ${REPOSITORY} is not ${digest}"
check_document "${scratch}/new" "${version}" "${keys}"

status=0
get_document "${channel}" "${scratch}/old" || status=$?
case ${status} in
  0)
    old=$(jq -r '.version' "${scratch}/old/release.json")
    is_version "${old}" || fail "'${old}' in ${channel} is not a version"
    # A fix for an older series, or a run that took longer than the next one.
    if [ "${old}" != "${version}" ] && [ "$(printf '%s\n' "${old}" "${version}" | sort -V | tail -1)" = "${old}" ]; then
      echo "::notice::${channel} stays at ${old}, which is newer than ${version}."
      exit 0
    fi
    ;;
  "${NOTHING}") ;;
  *) fail "cannot tell what ${channel} is" ;;
esac

if [ -z "${STORAGE}" ]; then
  log_in
  oras tag "${login[@]}" "${REPOSITORY}@${digest}" "${channel}"
else
  store_tag "${scratch}/new/index.json" "${channel}"
fi
get_document "${channel}" "${scratch}/now" || fail "${channel} is not there"
[ "$(digest_of "${scratch}/now/index.json")" = "${digest}" ] || fail "${channel} is not ${version}"
echo "${channel} is ${version} now"
