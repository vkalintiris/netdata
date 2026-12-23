#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs in the container of run-manager-service.sh.

set -u

home=/opt/t
state=/var/lib/netdata-manager
failed=0

report() { # NAME STATUS [DETAIL]
  if [ "$2" -eq 0 ]; then
    echo "ok   $1${3:+ ($3)}"
  else
    echo "FAIL $1${3:+ ($3)}"
    failed=$((failed + 1))
  fi
}
within() { # SECONDS COMMAND...
  local end=$((SECONDS + $1))
  shift
  until "$@"; do
    [ ${SECONDS} -lt ${end} ] || return 1
    sleep 0.1
  done
}
same() { [ "$1" = "$2" ]; }
nd() { /manager nd-manager "$@"; }
property() { systemctl show --value -p "$1" netdata; }
says() { nd status | grep -q "$1"; }
runs() { says "^Active  *$1" && says "^Running  *yes"; }
code() { # EXPECTED NAME COMMAND...
  local expected=$1 name=$2 got text
  shift 2
  text=$(nd "$@" 2>&1)
  got=$?
  same "${got}" "${expected}"
  report "${name}" $? "${got}: $(tail -n 1 <<< "${text}")"
}

mkdir -p "${home}" /etc/netdata
/manager prepare || exit 1
sed -e "s#^ExecStart=.*#ExecStart=/manager nd-manager run -P /run/netdata/netdata.pid -D#; s#@configdir_POST@#/etc/netdata#" \
  -e "s#@\(cache\|log\)dir_POST@#/var/\1/netdata#; s#@varlibdir_POST@#/var/lib/netdata#; s#RestartSec=30#RestartSec=1#" \
  /src/unit > /etc/systemd/system/netdata.service
within 60 systemctl is-system-running --quiet
systemctl daemon-reload

systemctl start netdata
report "it is ready without a release" $? "$(property ActiveState)"
main=$(property MainPID)
code 0 "a first release" update --from "${home}/releases/r1"
code 0 "an update" update --from "${home}/releases/r2.tar"
report "one process did both" "$(same "$(property MainPID)" "${main}"; echo $?)"
within 30 bash -c '! /manager nd-manager status | grep -q "On trial"'
report "the trial ends" $?
code 4 "a release that fails" update --from "${home}/releases/bad"
code 3 "it is held back" update --from "${home}/releases/bad"
report "systemd saw nothing" "$(same "$(property MainPID) $(property NRestarts)" "${main} 0"; echo $?)"

# The files that the service wrote have its group, and still nobody else may change them.
everybody_reads() {
  nd status > "${home}/before" 2>&1
  setpriv --reuid=65534 --regid=65534 --clear-groups /manager nd-manager status > "${home}/other" 2>&1 &&
    cmp -s "${home}/before" "${home}/other"
}
# The status tells times too, so the two can differ now and then.
within 5 everybody_reads
report "every user reads the status" $? "$(diff "${home}/before" "${home}/other")"
report "only root can write" "$(same "$(find "${state}" /run/netdata-manager ! -type l -perm /022 -print | tee /dev/stderr)" ""; echo $?)"

# As if it crashed. systemd kills the Agent with it and starts it again.
code 0 "another release" update --from "${home}/releases/r3" --accept-held
kill -KILL "${main}"
within 20 runs v2.14.2
report "it goes on after a crash" $? "restarts: $(property NRestarts)"
code 0 "a rollback" rollback
systemctl stop netdata
report "the stop was clean" "$(same "$(property Result) $(property ActiveState)" "success inactive"; echo $?)"
report "nothing is left" "$(! pgrep -u netdata >/dev/null; echo $?)"

# From a registry, by itself, and with a downloader that was taken over.
serve() { # RELEASE
  [ -z "${registry:-}" ] || kill "${registry}"
  /manager registry "$1" &
  registry=$!
}
fetchers() { pgrep -u netdata-fetch >/dev/null; }
rm -rf "${state:?}"/* && cp "${home}/programs" "${home}/programs.good"
sed -i 's/"downloader"\]/"hostile"]/' "${home}/programs"
cp "${home}/times" "${home}/times.good"
sed -i 's/"\(look\|first_retry\|trial\|retry\|period\|spread\)": *[0-9]*/"\1":300/g' "${home}/times"
serve r1
systemctl start netdata
main=$(property MainPID)
within 20 runs v2.14.0
report "the service gets its first release" $?
serve r2
within 20 runs v2.14.1
report "and the next one" $?
report "one process did both" "$(same "$(property MainPID) $(property NRestarts)" "${main} 0"; echo $?)"
cp "${home}/times.good" "${home}/times"
systemctl restart netdata
within 20 runs v2.14.1
within 5 bash -c '! pgrep -u netdata-fetch >/dev/null'
report "nothing of the downloader is left" $?
# An administrator does not see the files as the service does, but the same ones.
setpriv --reuid=netdata-fetch --clear-groups sleep 1000 &
within 5 fetchers
code 0 "a command" check
report "it ends every downloader" "$(! fetchers; echo $?)"
cp "${home}/programs.good" "${home}/programs"
kill "${registry}"
rm -f /etc/netdata-manager/config.yaml
systemctl stop netdata
rm -rf "${state:?}"/*
code 0 "a release from a file" update --from "${home}/releases/r1"

code 0 "an update of a stopped service" update --from "${home}/releases/bad" --accept-held
systemctl start netdata
within 20 says '^Returned  *from v2.14.3'
report "it returns after the start" $?
report "without systemd" "$(same "$(property NRestarts)" 0; echo $?)"

# Without a way back, systemd starts the service again and again, as it does today.
echo dies > "${home}/behaviour"
kill -KILL "$(cat "${home}/agent/pid")"
within 20 bash -c '[ "$(systemctl show --value -p NRestarts netdata)" -ge 2 ]'
report "systemd takes over in the end" $? "restarts: $(property NRestarts)"
rm "${home}/behaviour"
within 20 says '^Running  *yes'
report "and it recovers" $?
report "never two Agents at once" "$(! grep overlap "${home}/agent/log"; echo $?)"

[ "${failed}" -eq 0 ] || { nd status; journalctl --namespace=netdata -o cat --no-pager | tail -60; }
echo "${failed} checks failed"
exit $((failed > 0))
