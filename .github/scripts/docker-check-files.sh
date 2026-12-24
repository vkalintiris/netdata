#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Checks which files an image of packaging/manager/docker/ has, without starting the Agent.
#
# usage: docker-check-files.sh IMAGE regular|dem

set -euo pipefail

usage="usage: docker-check-files.sh IMAGE regular|dem"
image=${1:?${usage}} variant=${2:?${usage}}
case ${variant} in regular | dem) ;; *) echo "${usage}" >&2; exit 2 ;; esac

docker run --rm --pull=never --network=none --memory=512m --entrypoint /bin/sh "${image}" -euc '
  failed=0
  wrong() { echo "::error::the image: $*"; failed=1; }
  plugins=/usr/libexec/netdata/plugins.d
  conf=/usr/lib/netdata/conf.d

  for file in /usr/sbin/netdata /usr/sbin/nd-manager "${plugins}/apps.plugin" "${plugins}/go.d.plugin" "${plugins}/ha.plugin" \
    "${plugins}/wmi.plugin"; do
    [ -x "${file}" ] || wrong "${file} is missing or cannot be run"
  done
  # A release has the alerts of all its components.
  for file in ha.conf ha/group.conf health.d/ha.conf health.d/dem.conf; do
    [ -f "${conf}/${file}" ] || wrong "${conf}/${file} is missing"
  done
  # nd-manager gives the privileges.
  found=$(find /opt/netdata-release /usr/sbin/nd-manager -perm /6000)
  [ -z "${found}" ] || wrong "setuid or setgid: ${found}"

  for file in "${plugins}/dem.plugin" "${plugins%/*}/netdata-dem-runtime.sh" "${conf}/dem.conf"; do
    if [ "$1" = dem ]; then
      [ -r "${file}" ] || wrong "${file} is missing"
    else
      [ ! -e "${file}" ] || wrong "${file} is only for the variant dem"
    fi
  done
  [ "$1" = dem ] || [ ! -e /opt/netdata-dem-runtime ] || wrong "it has the browser runtime"
  for file in README.md topology-ip-asn.mmdb topology-ip-geo.mmdb topology-ip-intel.json; do
    [ -s "/usr/share/netdata/topology-ip-intel/${file}" ] || wrong "the IP data has no ${file}"
  done
  exit "${failed}"
' sh "${variant}"
echo "${image} has the files of the variant ${variant}"
