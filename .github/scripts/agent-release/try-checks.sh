#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs in a container of try.sh.
#
# usage: try-checks.sh new|old|offline|next|downloads|static VERSION [PREVIOUS [OLDEST]]
#   new   on a system without Netdata
#   offline  the same without a network, from the archive and the file with the release
#   old   on one with the packages of 2.13.1
#   next  on one with PREVIOUS, the release before
#   downloads  as offline, but with what kickstart itself gets from the download host
#   static  on one with the static installation of version 2, whose updater gets the archive from there
#   OLDEST  the oldest release that VERSION can return to

set -u

# They change the system that they run on.
[ -e /.dockerenv ] || { echo "$0 is only for the containers of try.sh" >&2; exit 2; }

case=$1 version=$2 previous=${3:-} oldest=${4:-}
state=/var/lib/netdata-manager
identity=/var/lib/netdata/registry/netdata.public.unique.id
failed=0
history=
export DEBIAN_FRONTEND=noninteractive

report() { # NAME STATUS [DETAIL]
  if [ "$2" -eq 0 ]; then
    echo "ok   $1"
  else
    echo "FAIL $1${3:+ ($3)}"
    failed=$((failed + 1))
  fi
}
check() { # NAME COMMAND...
  local name=$1 status=0
  shift
  "$@" > /tmp/log 2>&1 < /dev/null || status=$?
  report "${name}" "${status}" "$(tail -c 1500 /tmp/log)"
}
within() { # SECONDS COMMAND...
  local end=$((SECONDS + $1))
  shift
  until "$@"; do
    [ ${SECONDS} -lt ${end} ] || return 1
    sleep 1
  done
}
answers() { curl -sf --max-time 5 http://localhost:19999/api/v1/info > /dev/null; }
has_data() { curl -sf --max-time 5 'http://localhost:19999/api/v1/data?chart=system.cpu&after=-5&format=csv' | grep -q '^[0-9]'; }
# Collects for some time, so that the release after this one has something to lose.
make_history() {
  within 60 has_data
  history="${history} $(date +%s)"
  sleep 15
}
# Whether the Agent has the metrics of all times that make_history noted, also of those with another release.
has_history() {
  local since
  for since in ${history}; do
    curl -sf --max-time 5 "http://localhost:19999/api/v1/data?chart=system.cpu&after=${since}&before=$((since + 14))&points=14&format=csv&options=seconds" > /tmp/history
    # Seconds without data are in it too, as zero or null.
    awk -F , -v since="${since}" 'NR > 1 { for (i = 2; i <= NF; i++) if ($i + 0 > 0) { n++; break } }
      END { print n + 0 " of 14 seconds since " since; exit n + 0 < 10 }' /tmp/history || return 1
  done
}
runs() { # VERSION
  local status
  status=$(nd-manager status --json 2> /dev/null | tr -d ' \n')
  grep -q "\"active\":{[^}]*\"version\":\"$1\"" <<< "${status}" && grep -q '"running":{[^}]*"answers":true' <<< "${status}" && answers
}
migrated() { [ ! -e "${state}/before" ] && ! systemctl --quiet is-active netdata-migrate.service; }

install_package() {
  if command -v apt-get > /dev/null; then
    # From a repository, so that apt replaces the packages of before by itself.
    rm -f /etc/apt/sources.list.d/* /etc/apt/sources.list
    mkdir /repo
    cp /packages/deb/*.deb /repo/
    (cd /repo && apt-ftparchive packages . > Packages)
    echo 'deb [trusted=yes] file:/repo ./' > /etc/apt/sources.list.d/try.list
    apt-get update && apt-get install -y netdata
  else
    dnf install -y --disablerepo='*' /packages/rpm/netdata-[0-9]*.rpm
  fi
}
# Its own registry is out of reach.
use_registry() {
  install -D -m 0644 /ca.crt /etc/netdata-manager/try-ca.crt
  printf 'download:\n  sources: [{repository: "registry:5000/netdata/agent"}]\n  ca_file: /etc/netdata-manager/try-ca.crt\n' \
    >> /etc/netdata-manager/config.yaml
}

# As --prepare-offline-install-source leaves it.
prepare_offline() {
  mkdir /offline
  cp /packages/archive/*.gz.run "/files/netdata-release-$(uname -m)-"*.tar /offline/
  echo stable > /offline/channel
  (cd /offline && for file in *; do echo "${file} $(stat -c %s "${file}") $(sha256sum "${file}" | cut -d ' ' -f 1)"; done > /Manifest)
  mv /Manifest /offline/
}

install_static() {
  mkdir -p /opt/netdata/etc/netdata
  printf '[plugins]\n    ebpf = no\n    ebpf-go = no\n' > /opt/netdata/etc/netdata/netdata.conf
  sh /static.run --quiet --accept -- --disable-telemetry
}
# As it is after it has updated itself. Until version 3 is allowed for all, an administrator has to allow it.
prepare_updater() {
  local installed=/opt/netdata/usr/libexec/netdata/netdata-updater.sh major=${version#v}
  cat /netdata-updater.sh > "${installed}"
  echo "NETDATA_ACCEPT_MAJOR_VERSIONS=\"1 2 ${major%%.*}\"" > /opt/netdata/etc/netdata/netdata-updater.conf
  "${installed}" --enable-auto-updates
}

within 60 test -S /run/systemd/private
systemctl is-system-running --wait > /dev/null 2>&1

if [ "${case}" = static ]; then
  identity=/opt/netdata/var/lib/netdata/registry/netdata.public.unique.id
  check "the static installation of version 2" install_static
  within 120 answers
  report "its Agent answers" $?
  within 30 test -s "${identity}"
  before=$(cat "${identity}")
  identity=/var/lib/netdata/registry/netdata.public.unique.id
  check "the updater of this version" prepare_updater
  export NETDATA_ARTIFACT_URL_PREFIX=file:///downloads
  check "it installs the archive" /opt/netdata/usr/libexec/netdata/netdata-updater.sh --force-update \
    --not-running-from-cron --no-updater-self-update
  within 60 test -s /etc/netdata-manager/config.yaml
  report "the migration has started" $?
  use_registry
  systemctl restart netdata-migrate.service
  within 600 migrated
  report "the migration ends" $? "$(journalctl -o cat -n 20 -u netdata-migrate.service)"
elif [ "${case}" = old ]; then
  within 120 answers
  report "the Agent of 2.13.1 answers" $?
  within 30 test -s "${identity}"
  before=$(cat "${identity}")
  check "the package replaces it" install_package
  check "the old Agent goes on" answers
  # The migration writes the settings of the old Agent there first.
  within 60 test -s /etc/netdata-manager/config.yaml
  report "the migration has started" $?
  use_registry
  # It would try again by itself, but only minutes later.
  systemctl restart netdata-migrate.service
  within 600 migrated
  report "the migration ends" $? "$(journalctl -o cat -n 20 -u netdata-migrate.service)"
else
  # Without it, an Agent looks for Netdata on the internet.
  mkdir -p /etc/netdata
  printf '[plugins]\n    ebpf = no\n    ebpf-go = no\n' > /etc/netdata/netdata.conf
  touch /etc/netdata/.opt-out-from-anonymous-statistics
fi

if [ "${case}" = offline ]; then
  prepare_offline
  check "kickstart installs without a network" sh /kickstart.sh --non-interactive --offline-install-source /offline
elif [ "${case}" = downloads ]; then
  check "kickstart gets the files" env NETDATA_ARTIFACT_URL_PREFIX=file:///downloads \
    sh /kickstart.sh --non-interactive --prepare-offline-install-source /offline --offline-architecture "$(uname -m)"
  check "they install without a network" sh /offline/install.sh --non-interactive
elif [ "${case}" != old ] && [ "${case}" != static ]; then
  use_registry
  # The service would install the newest release at once.
  [ "${case}" != next ] || systemctl mask netdata.service > /dev/null 2>&1
  check "the package can be installed" install_package
  if [ "${case}" = next ]; then
    # An update would refuse a release that is older than the package.
    check "${previous} can be installed" nd-manager rollback "${previous}" --from /previous
    systemctl unmask netdata.service > /dev/null 2>&1
  fi
  systemctl enable netdata.service > /dev/null 2>&1
  systemctl restart netdata.service
fi

if [ "${case}" = next ]; then
  within 600 runs "${previous}"
  report "${previous} runs" $? "$(nd-manager status 2>&1 | tail -20)"
  make_history
  check "update to this one" nd-manager update --accept-major
fi
within 600 runs "${version}"
report "${version} runs" $? "$(nd-manager status 2>&1 | tail -20)"
within 60 has_data
report "it collects" $?
check "its files are those of the release" nd-manager verify
if [ "${case}" = old ] || [ "${case}" = static ]; then
  check "the identity is the same" test "$(cat "${identity}")" = "${before}"
fi
[ "${case}" != static ] || check "the updater stays on" sh -c 'ls /etc/cron.daily/netdata-updater*'

if [ "${case}" = next ] && [ "$(printf '%s\n' "${oldest}" "${previous}" | sort -V | head -1)" = "${oldest}" ]; then
  # Whether 'oldest_rollback' is true shows only here: the release of before has to live with what this one did to the databases.
  make_history
  check "${version} has the metrics of ${previous}" has_history
  check "roll back" nd-manager rollback
  check "${previous} runs again" within 120 runs "${previous}"
  make_history
  check "${previous} has all metrics" has_history
  check "update again" nd-manager update --accept-major --accept-held
  check "${version} runs again" within 120 runs "${version}"
  within 60 has_data
  check "${version} has all metrics" has_history
elif [ "${case}" = next ]; then
  # What the release says about itself has to be true for nd-manager too.
  refused=0
  ! nd-manager rollback > /tmp/log 2>&1 || refused=1
  report "no way back to ${previous}, which is older than ${oldest}" ${refused} "$(tail -c 1500 /tmp/log)"
  check "${version} still runs" runs "${version}"
fi

restarts=$(systemctl show --value -p NRestarts netdata.service)
report "systemd had nothing to restart" "$([ "${restarts}" = 0 ]; echo $?)" "${restarts}"
[ ${failed} -eq 0 ] || journalctl -b --no-pager -o short-monotonic -u 'netdata*' 2> /dev/null | tail -60
echo "${case}: ${failed} failed, ${SECONDS} s"
[ ${failed} -eq 0 ]
