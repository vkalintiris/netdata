#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Publishes a release under its version, and under nothing else: channel.sh gives it to the users of a channel. It can be
# repeated after an interruption: the version gets its name last, when all files are there.
#
# usage: publish.sh RELEASE KEYS REPOSITORY STORAGE
#   RELEASE     release.tar or the directory of an OCI layout
#   KEYS        a directory of trusted-key.sh
#   REPOSITORY  where clients find the releases, such as registry.example.com/netdata/agent
#   STORAGE     'registry' if REPOSITORY is a registry. It gets the release with oras, which logs in as REGISTRY_USER with
#               REGISTRY_PASSWORD. Otherwise a directory for rclone, such as r2:bucket, which clients see as
#               https://HOST/. It gets plain files under the names that clients ask a registry for
#
# The output 'digest' is that of the release that clients get. It is an earlier one with another signature, if that has the
# same document.

set -euo pipefail
. "$(dirname "$0")/lib.sh"

usage="usage: publish.sh RELEASE KEYS REPOSITORY STORAGE"
: "${4:?${usage}}"
release=$1 keys=$2 REPOSITORY=$3 STORAGE=$4
[ "${STORAGE}" != registry ] || STORAGE=
make_scratch
open_layout "${release}"
open_document "${scratch}/ours"
check_document "${scratch}/ours" "${version}" "${keys}"

copy_to_registry() {
  log_in
  # Without --force, oras does not look at the parts of what is there already.
  oras cp --no-tty --force "${login[@]/#--registry-config/--to-registry-config}" --from-oci-layout \
    "${layout}@${index}" "${REPOSITORY}:${version}"
}

# Clients ask for the files of a release by their digests, so those never change. A tag does.
store() { # DIRECTORY TYPE
  rclone copy --checksum --no-traverse --header-upload "Content-Type: $2" \
    --header-upload "Cache-Control: public, max-age=31536000, immutable" "$1" "${STORAGE}/v2/${REPOSITORY#*/}"
}
copy_files() {
  local digest
  mkdir -p "${scratch}"/{archives,manifests,index}/{blobs,manifests}
  while read -r digest; do
    cp "$(blob "${digest}")" "${scratch}/manifests/manifests/${digest}"
    jq -re '.config.digest, .layers[].digest' "$(blob "${digest}")"
  done < <(jq -re '.manifests[].digest' "$(blob "${index}")") | sort -u > "${scratch}/blobs"
  while read -r digest; do
    ln -s "$(realpath "$(blob "${digest}")")" "${scratch}/archives/blobs/${digest}"
  done < "${scratch}/blobs"
  cp "$(blob "${index}")" "${scratch}/index/manifests/${index}"
  # In this order, so that nothing is there before what it names.
  RCLONE_COPY_LINKS=true store "${scratch}/archives" application/octet-stream
  store "${scratch}/manifests" "${MANIFEST}"
  store "${scratch}/index" "${INDEX}"
  store_tag "$(blob "${index}")" "${version}"
}

status=0
get_document "${version}" "${scratch}/theirs" || status=$?
case ${status} in
  0)
    cmp --silent "${scratch}/ours/release.json" "${scratch}/theirs/release.json" ||
      fail "${version} was published before, and is another release. A version cannot be published twice"
    check_document "${scratch}/theirs" "${version}" "${keys}"
    index=$(digest_of "${scratch}/theirs/index.json")
    echo "${version} was published before, as ${index}"
    ;;
  "${NOTHING}")
    if [ -z "${STORAGE}" ]; then copy_to_registry; else copy_files; fi
    echo "${version} is published, as ${index}"
    ;;
  *) fail "cannot tell whether ${version} was published before" ;;
esac
output digest "${index}"
