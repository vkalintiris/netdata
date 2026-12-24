#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Builds ibm.d.plugin and adds it to the tree of a release, with the MQ client of IBM. That client is only there for x86_64
# with glibc, so the plugin cannot be part of the static build. packaging/makeself/build-static.sh runs this when it builds
# for a release.
#
# usage: add-ibm.sh TREE [IMAGE]
#   TREE   as release-tree.sh makes it. The build must be of the same source
#   IMAGE  defaults to netdata/package-builders:rockylinux8-v2, which has the oldest glibc of all distributions that
#          packages are built for. The plugin runs with this glibc and later ones
#
# DOCKER is the program to run containers with, by default docker.

set -euo pipefail

usage="usage: add-ibm.sh TREE [IMAGE]"
tree=$(realpath "${1:?${usage}}")
image=${2:-netdata/package-builders:rockylinux8-v2}
docker=${DOCKER:-docker}
repo=$(realpath "$(dirname "$0")/../..")

[ -x "${tree}/usr/libexec/netdata/plugins.d/go.d.plugin" ] || { echo "${tree} is not the tree of a release" >&2; exit 1; }
mkdir -p "${repo}/artifacts/cache"

"${docker}" run --rm --platform linux/amd64 -v "${repo}:/netdata:ro" -v "${repo}/artifacts/cache:/work/artifacts/cache" \
  -v "${tree}:/tree" -w /work "${image}" bash -euc '
    umask 022
    mq=/work/tmp/ibm_mq new=/work/new
    ln -s /netdata/packaging .
    /netdata/.github/scripts/prep-ibm-mq-libs.sh > prep.log 2>&1 || { tail -20 prep.log >&2; exit 1; }

    # The definition of the native packages, with nothing but this plugin.
    cmake -S /netdata -B build -G Ninja -DCMAKE_INSTALL_PREFIX=/ -DDEFAULT_FEATURE_STATE=Off -DENABLE_PLUGIN_SCRIPTS=Off \
      -DENABLE_DASHBOARD=Off -DENABLE_PLUGIN_IBM=On -DFETCHCONTENT_SOURCE_DIR_IBM_MQ="${mq}" \
      -DProtobuf_LIBRARY=/usr/lib64/libprotobuf.so
    cmake --build build --target ibm-plugin
    DESTDIR=${new} cmake --install build --component plugin-ibm

    # The tool of IBM for programs that bring the client along. It leaves out what needs other settings: 32-bit programs,
    # which nd-build-release refuses, samples, headers and other languages. Licenses and notices stay.
    mkdir -p "${new}/usr/lib/netdata"
    env genmqpkg_inctls=1 bash "${mq}/bin/genmqpkg.sh" -b "${new}/usr/lib/netdata/ibm-mqclient"

    # Its files are read-only even for their owner.
    chmod -R u=rwX,go=rX "${new}"
    chown -R --reference=/tree "${new}"
    chown --reference=/tree /work/artifacts/cache/*IBM-MQC-Redist*
    # Merges the directories, so a second run replaces the files.
    rm -rf /tree/usr/lib/netdata/ibm-mqclient
    cp -a "${new}/usr" /tree/

    # Starts it with the libraries of the tree.
    plugins=/tree/usr/libexec/netdata/plugins.d
    version=$("${plugins}/ibm.d.plugin" --version)
    agent=$("${plugins}/go.d.plugin" --version)
    [ "${version#*, }" = "${agent#*, }" ] || { echo "${version}, but ${agent}" >&2; exit 1; }
  '
