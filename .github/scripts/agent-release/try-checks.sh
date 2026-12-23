#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs in a container of try.sh.
#
# usage: try-checks.sh new|old VERSION [PREVIOUS]

set -u

case=$1 version=$2 previous=${3:-}
state=/var/lib/netdata-manager
identity=/var/lib/netdata/registry/netdata.public.unique.id
failed=0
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
    dnf install -y --disablerepo='*' /packages/rpm/*.rpm
  fi
}
# Its own registry is out of reach.
use_registry() {
  install -D -m 0644 /ca.crt /etc/netdata-manager/try-ca.crt
  printf 'download:\n  sources: [{repository: "registry:5000/netdata/agent"}]\n  ca_file: /etc/netdata-manager/try-ca.crt\n' \
    >> /etc/netdata-manager/config.yaml
}

within 60 test -S /run/systemd/private
systemctl is-system-running --wait > /dev/null 2>&1

if [ "${case}" = old ]; then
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
  use_registry
  check "the package can be installed" install_package
  systemctl enable netdata.service > /dev/null 2>&1
  systemctl restart netdata.service
fi

within 600 runs "${version}"
report "${version} runs" $? "$(nd-manager status 2>&1 | tail -20)"
within 60 has_data
report "it collects" $?
check "its files are those of the release" nd-manager verify
[ "${case}" != old ] || check "the identity is the same" test "$(cat "${identity}")" = "${before}"

if [ -n "${previous}" ] && [ "${case}" = new ]; then
  check "return to the release before" nd-manager rollback "${previous}" --from /previous
  check "${previous} runs" within 120 runs "${previous}"
  check "update to this one" nd-manager update --accept-held
  check "${version} runs again" within 120 runs "${version}"
  check "roll back" nd-manager rollback
  check "${previous} runs again" within 120 runs "${previous}"
fi

restarts=$(systemctl show --value -p NRestarts netdata.service)
report "systemd had nothing to restart" "$([ "${restarts}" = 0 ]; echo $?)" "${restarts}"
[ ${failed} -eq 0 ] || journalctl -b --no-pager -o short-monotonic -u 'netdata*' 2> /dev/null | tail -60
echo "${case}: ${failed} failed, ${SECONDS} s"
[ ${failed} -eq 0 ]
