#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Signs the DEBs and sends all packages to the repositories, as packaging.yml does with those of today. The hosts sign the
# RPMs and the metadata, after this script has ended.
#
# usage: upload-packages.sh PACKAGES VERSION FINGERPRINT HOST...
#   PACKAGES     has a directory 'packages-ARCH' with 'deb' and 'rpm' for each processor
#   VERSION      of the release: it decides the repositories
#   FINGERPRINT  of the key, which gpg has
#
# Every host must take all of them, because the channel follows and its systems need the packages.

set -euo pipefail
. "$(dirname "$0")/lib.sh"

usage="usage: upload-packages.sh PACKAGES VERSION FINGERPRINT HOST..."
: "${4:?${usage}}"
packages=$1 version=$2 fingerprint=$3
shift 3
here=$(realpath "$(dirname "$0")")
is_version "${version}" || fail "'${version}' is not a version"
make_scratch

if [ "$(channel_of "${version}")" = nightly ]; then
  repositories=(netdata/netdata-edge)
else
  read -ra repositories <<< "$(python3 "${here}/../gen-package-repos.py" "${version#v}" netdata/netdata)"
fi

python3 "${here}/destinations.py" > "${scratch}/destinations"
# All of them have to be there before the first one goes out.
while read -r _ _ format processor; do
  compgen -G "${packages}/packages-${processor}/${format}/*.${format}" > /dev/null || fail "there is no ${format} for ${processor}"
done < "${scratch}/destinations"
for deb in "${packages}"/packages-*/deb/*.deb; do
  debsigs --sign=origin --default-key="${fingerprint}" "${deb}"
done

for host in "$@"; do
  for repository in "${repositories[@]}"; do
    while read -r distribution arch format processor; do
      # package-upload.sh sends everything that is in its directory, also from the call before.
      mkdir "${scratch}/staging"
      TMPDIR=${scratch}/staging "${here}/../package-upload.sh" "${host}" "${distribution}" "${arch}" "${format}" "${repository}" \
        "${packages}/packages-${processor}/${format}" < /dev/null
      rm -r "${scratch}/staging"
    done < "${scratch}/destinations"
  done
done
