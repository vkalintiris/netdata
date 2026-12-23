#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# The cases of run-package.sh. 'run CASE' runs one in its container.

set -u

export DEBIAN_FRONTEND=noninteractive LC_ALL=C SYSTEMD_COLORS=0
state=/var/lib/netdata-manager
before=${state}/before
guard=/run/systemd/system/netdata.service.d/netdata-migrate.conf
updater=/usr/libexec/netdata/netdata-updater.sh
failed=0

if command -v dpkg > /dev/null; then format=deb; else format=rpm; fi
if command -v apt-get > /dev/null; then manager=apt
elif command -v dnf > /dev/null; then manager=dnf
else manager=zypper
fi

# ---------------------------------------------------------------------------------------------------------------------
# Tools

report() { # NAME STATUS [DETAIL]
  if [ "$2" -eq 0 ]; then
    echo "ok   $1${3:+ ($3)}"
  else
    echo "FAIL $1${3:+ ($3)}"
    failed=$((failed + 1))
  fi
}
check() { # NAME COMMAND...
  local name=$1
  shift
  "$@" > /tmp/check 2>&1
  report "${name}" $? "$(head -c 300 /tmp/check | tr '\n' ' ')"
}
fails() { ! "$@"; }
same() { # WHAT EXPECTED GOT
  local detail
  [ "$2" = "$3" ] && detail=$3 || detail="wanted '$2', got '$3'"
  [ "$2" = "$3" ]
  report "$1" $? "${detail}"
}
within() { # SECONDS COMMAND...
  local end=$((SECONDS + $1))
  shift
  until "$@"; do
    [ ${SECONDS} -lt ${end} ] || return 1
    sleep 0.2
  done
}

# Runs a command as a script would, without a terminal, and keeps what it prints.
with() { # EXPECTED_STATUS COMMAND...
  local expected=$1 got
  shift
  echo "+ $*"
  "$@" > /tmp/log 2>&1 < /dev/null
  got=$?
  [ "${expected}" = any ] || [ "${got}" -eq "${expected}" ]
  report "$1 ends with ${expected}" $? "${got}"
  # dpkg names the directories of the earlier packages that still have files of the user: that is allowed.
  # 'Failed to' is systemctl. dpkg says 'error processing', rpm 'scriptlet failed'.
  if [ "${expected}" = 0 ] && grep -E "^(Failed to|dpkg: (error|warning))|scriptlet failed|error processing|: not found|No such file|cannot (stat|open|create)" /tmp/log |
    grep -v "${allowed_output:-^\$}\|unable to delete old directory\|not empty so not removed\|warning: downgrading" > /tmp/bad; then
    report "nothing in the output looks wrong" 1 "$(head -5 /tmp/bad)"
  fi
  [ "${expected}" = any ] || [ "${got}" -eq "${expected}" ] || tail -40 /tmp/log
}

property() { systemctl show --value -p "$1" "${2:-netdata.service}"; }
pid() { property MainPID; }
program() { basename "$(readlink "/proc/$(pid)/exe" | sed 's/ (deleted)//')"; }
active() { systemctl --quiet is-active "${1:-netdata.service}"; }
inactive() { ! active "$@"; }
enabled() { systemctl is-enabled "${1:-netdata.service}" 2> /dev/null; }
agent_answers() { curl -sf --max-time 5 http://localhost:19999/api/v1/info > /dev/null; }
manager_runs() { active && [ "$(program)" = nd-manager ]; }
migrated() { [ ! -e "${before}" ] && [ ! -e "${guard}" ] && inactive netdata-migrate.service; }

version_of() { # PACKAGE
  if [ ${format} = deb ]; then
    dpkg-query -W -f '${db:Status-Status} ${Version}' "$1" 2> /dev/null | sed -n 's/^installed //p'
  else
    ! rpm -q "$1" > /dev/null || rpm -q --qf '%{VERSION}' "$1"
  fi
}
packages() {
  if [ ${format} = deb ]; then
    dpkg-query -W -f '${db:Status-Status} ${Package} ${Version}\n' 'netdata*' 2> /dev/null |
      grep -v '^not-installed\| netdata-repo'
  else
    rpm -qa --qf 'installed %{NAME} %{VERSION}\n' 'netdata*' | grep -v ' netdata-repo' | sort
  fi
}
new_version() { ls /packages/"$1" | sed -n 's/^netdata[_-]\([0-9][^_-]*\)[_-].*/\1/p'; }
new=$(new_version new 2> /dev/null)
newer=$(new_version newer 2> /dev/null)

# ---------------------------------------------------------------------------------------------------------------------
# Repositories and package managers

without_network() {
  case ${manager} in
    apt) find /etc/apt -name '*.list' -o -name '*.sources' | grep -v netdata | xargs -r rm ;;
    dnf) find /etc/yum.repos.d -name '*.repo' ! -name 'netdata*' -delete ;;
    zypper) [ ! -s /repositories ] || xargs -n 1 zypper -q modifyrepo -d < /repositories > /dev/null ;;
  esac
}
offer() { # new | newer
  mkdir -p "/repo/$1"
  cp /packages/"$1"/* "/repo/$1/"
  case ${manager} in
    apt)
      (cd "/repo/$1" && apt-ftparchive packages . > Packages)
      echo "deb [trusted=yes] file:/repo/$1 ./" > "/etc/apt/sources.list.d/netdata-$1.list"
      apt-get update -qq 2> /dev/null
      ;;
    dnf)
      createrepo_c -q "/repo/$1"
      printf '[netdata-%s]\nname=%s\nbaseurl=file:///repo/%s\ngpgcheck=0\nenabled=1\n' "$1" "$1" "$1" \
        > "/etc/yum.repos.d/netdata-$1.repo"
      ;;
    zypper)
      createrepo_c -q "/repo/$1"
      zypper -q -n addrepo --no-gpgcheck --priority 50 "file:///repo/$1" "netdata-$1"
      ;;
  esac
}
withdraw_old() {
  case ${manager} in
    apt)
      rm -f /etc/apt/sources.list.d/netdata.list
      apt-get update -qq 2> /dev/null
      ;;
    dnf) rm -f /etc/yum.repos.d/netdata.repo ;;
    zypper) zypper -q -n removerepo netdata ;;
  esac
}
get() { # install | upgrade | remove
  case "${manager} $1" in
    'apt install') with 0 apt-get install -y -q netdata ;;
    'apt upgrade') with 0 apt-get --only-upgrade install -y -q netdata ;;
    'apt remove') with 0 apt-get remove -y -q netdata ;;
    'dnf install') with 0 dnf install -y netdata ;;
    'dnf upgrade') with 0 dnf upgrade -y netdata ;;
    'dnf remove') with 0 dnf remove -y netdata ;;
    'zypper install') with 0 zypper -n install netdata ;;
    'zypper upgrade') with 0 zypper -n update netdata ;;
    'zypper remove') with 0 zypper -n remove netdata ;;
  esac
}

# ---------------------------------------------------------------------------------------------------------------------
# An earlier installation, and what must be left of it

# nd-manager is a script here, which starts its test binary. That has signed releases, whose Agents are scripts too, or
# with REAL those of /real.
prepare_manager() {
  [ -e /nd-manager ] && [ ! -e /opt/t/key ] || return 0
  if [ -d /real ]; then
    mkdir -p /opt/t/releases
    find /real -maxdepth 1 -type f ! -name manager -exec cp {} /opt/t/ \;
    ln -s /real/layout-0 /opt/t/releases/p300
    ln -s /real/layout-1 /opt/t/releases/p301
  else
    /nd-manager releases
  fi
}

# The registry is there, and an administrator says where. Until then nothing can be downloaded.
registry=127.0.0.1:5999
connect() {
  local version newest=p300
  version=$(cat /opt/t/version 2> /dev/null)
  # An older release than the package is refused.
  [ "$(version_of netdata)" != "${newer}" ] || newest=p301
  pgrep -f '^/nd-manager serve' > /dev/null || {
    setsid /nd-manager serve "${registry}" "stable=${newest}" "nightly=${newest}" v3.0.0=p300 v3.0.1=p301 ${version:+"${version}=p300"} < /dev/null > /tmp/registry.log 2>&1 &
  }
  within 30 test -s /etc/netdata-manager/config.yaml || return
  grep -q '^download:' /etc/netdata-manager/config.yaml ||
    printf "download:\n  sources:\n    - {repository: '%s/netdata/agent', plain_http: true}\n" "${registry}" >> /etc/netdata-manager/config.yaml
}
# Without the registry of the tests.
all_running() {
  local pid
  for pid in $(pgrep 'nd-manager|netdata'); do
    tr '\0' ' ' 2> /dev/null < "/proc/${pid}/cmdline" | grep -v '^/nd-manager serve'
  done
}
release_answers() { nd-manager status --json 2> /dev/null | tr -d ' \n' | grep -q '"running":{[^}]*"answers":true'; }

# What an administrator may have done.
use_the_agent() {
  within 60 agent_answers
  report "the old Agent runs" $? "$(version_of netdata), $(packages | wc -l) packages"
  mkdir -p /etc/netdata/health.d /etc/systemd/system/netdata.service.d
  echo 'alarm: mine' > /etc/netdata/health.d/mine.conf
  echo '# token' > /etc/netdata/claim.conf
  chgrp netdata /etc/netdata/claim.conf
  chmod 0640 /etc/netdata/claim.conf
  printf '[Service]\nLimitNOFILE=4242\n' > /etc/systemd/system/netdata.service.d/limits.conf
  systemctl daemon-reload
  echo lib > /var/lib/netdata/marker
  echo cache > /var/cache/netdata/marker
  chown netdata:netdata /var/lib/netdata/marker /var/cache/netdata/marker
  "${updater}" --enable-auto-updates > /dev/null 2>&1
  within 30 test -s /var/lib/netdata/registry/netdata.public.unique.id
  # It changes the mode of some files at every start of the system.
  systemd-tmpfiles --create /usr/lib/tmpfiles.d/netdata.conf
  user_files > /tmp/user-files
}
user_files() {
  (
    cd / && for file in etc/netdata/health.d/mine.conf etc/netdata/claim.conf etc/netdata/netdata.conf \
      etc/netdata/netdata-updater.conf var/lib/netdata/registry/netdata.public.unique.id var/lib/netdata/marker var/cache/netdata/marker \
      etc/systemd/system/netdata.service.d/limits.conf; do
      echo "$(stat -c '%n %a %U:%G' "${file}") $(md5sum < "${file}")"
    done
  ) 2>&1
}
nothing_lost() {
  user_files > /tmp/user-files-now
  diff /tmp/user-files /tmp/user-files-now > /tmp/lost
  report "nothing of the user is lost or changed" $? "$(head -c 400 /tmp/lost)"
}
updates_are() { # on | off
  local got=off
  # The second is what the script of the earlier packages says.
  "${updater}" --auto-update-status 2>&1 | grep -q ' are on\| are ENABLED' && got=on
  same "updates of the package are $1" "$1" "${got}"
}

only_new_packages() { # VERSION
  local wrong
  same "the package has the new version" "$1" "$(version_of netdata)"
  # netdata-user can stay: it only has a file for systemd-sysusers, and the way back needs it.
  wrong=$(packages | grep -v " $1\$" | grep -v '^config-files\| netdata-user ' | tr '\n' ' ')
  [ ${format} = deb ] || wrong=$(packages | grep -v '^installed netdata [^ ]*$' | tr '\n' ' ')
  same "no old package is installed" "" "${wrong}"
  if [ ${format} = deb ]; then same "dpkg has no complaints" "" "$(dpkg --audit)"; fi
}

# The state after the package manager and before the end of the migration. The old Agent has the process $1.
in_between() { # PID
  same "the old Agent goes on" "$1 netdata" "$(pid) $(program)"
  check "it answers" agent_answers
  check "the migration waits" active netdata-migrate.service
  check "the names of the old packages are known" grep -q '^netdata 2\.' "${before}"
  cp "${before}" /tmp/before
  same "the package with the repository is none of them" "" "$(grep repo "${before}")"
  systemctl restart netdata.service > /tmp/check 2>&1
  report "nobody can restart it" "$(($? == 0))" "$(head -1 /tmp/check)"
  systemctl daemon-reload
  same "a reload does not touch it" "$1 active" "$(pid) $(property ActiveState)"
}
complete_migration() { # EXPECTED_ENABLED
  connect
  within 120 migrated
  report "the migration ends" $? "$(journalctl -o cat -n 1 -u netdata-migrate.service)"
  within 30 manager_runs
  report "nd-manager runs" $? "$(program)"
  within 30 release_answers
  report "the new Agent answers" $? "$(readlink "${state}/store/current")"
  same "the service is $1" "$1" "$(enabled)"
  same "no old Agent is left" "" "$(old_agents)"
  same "no restart by systemd" 0 "$(property NRestarts)"
}
# Those of a release run from the store. The scripts of the tests run in a shell.
old_agents() {
  local pid
  for pid in $(pgrep -x netdata); do
    readlink "/proc/${pid}/exe" | grep -v "^${state}/store/\|/\(dash\|bash\|sh\)$"
  done
}
# As the packages of before. Names without a component have to be told.
components_as_before() {
  local installed missing name
  installed=" $(nd-manager status --json | tr -d ' \n' | sed -n 's/.*"installed":\[\([^]]*\)\].*/\1/p' | tr -d '"' | tr ',' ' ') "
  journalctl -o cat -u netdata-migrate.service > /tmp/told
  missing=
  for name in $(sed -n 's/^netdata-\(plugin-\)\{0,1\}\([^ ]*\) .*/\2/p' /tmp/before); do
    case "${name}" in
      user | ibm-libs) continue ;;
      ebpf-legacy-code) name=ebpf-code-legacy ;;
      freeipmi) name=ipmi ;;
    esac
    case "${installed}" in *" ${name} "*) continue ;; esac
    grep -q "Goes away: '${name}'" /tmp/told || missing="${missing} ${name}"
  done
  same "components are those of before" "" "${missing}"
  grep "Goes away" /tmp/told
  [ -d /real ] || same "a new component is only told" "" "$(echo "${installed}" | grep novel)$(grep -q 'New, not installed: novel' /tmp/told || echo 'not told')"
}
# What the migration decides for the administrator.
configuration_is() { # LINE...
  local line
  for line in "$@"; do
    check "the configuration has '${line}'" grep -qx "${line}" /etc/netdata-manager/config.yaml
  done
}
# The new one gives no program the rights of its owner, and no file has capabilities.
no_privileged_files() {
  same "no file is setuid or has capabilities" "" "$({
    find "${state}" /usr/libexec/netdata /usr/sbin/nd-manager /etc/netdata /var/lib/netdata /var/cache/netdata -xdev -type f -perm /6000 2> /dev/null
    ! command -v getcap > /dev/null || getcap -r "${state}" /usr/libexec/netdata 2> /dev/null
  } | tr '\n' ' ')"
}
upgraded() { # COMMAND...: an upgrade by any way that people use
  local old
  use_the_agent
  # A file that the administrator and the package both have.
  echo '# mine' >> /etc/logrotate.d/netdata
  old=$(pid)
  offer new
  "$@"
  only_new_packages "${new}"
  check "the users exist" users_exist
  in_between "${old}"
  complete_migration enabled
  components_as_before
  configuration_is 'updates: true'
  no_privileged_files
  nothing_lost
  same "a changed file of the package stays" "# mine" "$(tail -1 /etc/logrotate.d/netdata)"
  updates_are on
  check "the daily job has its program" test -x "$(readlink -f "$(ls -d /etc/cron.daily/netdata-updater* | head -1)")"
  same "files that dpkg or rpm put aside" "" \
    "$(find /etc -name '*.dpkg-*' -o -name '*.rpmsave' -o -name '*.rpmnew' | grep netdata | tr '\n' ' ')"
}

# ---------------------------------------------------------------------------------------------------------------------
# Cases. The comment says what its container has, and which formats have the case. nothing: systemd does not run.
# old: the earlier packages. old-nothing: both. distribution: the packages of the distribution itself.

case_fresh() { # clean deb rpm
  offer new
  get install
  only_new_packages "${new}"
  check "the users exist" users_exist
  check "the state is the user's" test "$(stat -c %U /var/lib/netdata)" = netdata
  if [ ${format} = deb ]; then
    # As the earlier packages.
    same "it runs" nd-manager "$(program)"
  else
    same "it does not run" inactive "$(property ActiveState)"
    systemctl start netdata.service
  fi
  same "it starts with the system" enabled "$(enabled)"
  within 20 manager_runs
  report "nd-manager waits for a release" $? "$(property StatusText)"
  same "there is no migration" inactive "$(property ActiveState netdata-migrate.service)"
  check "no migration is pending" migrated
  updates_are off
  same "the installation type" "binpkg-${format}" "$(. /etc/netdata/.install-type && echo "${INSTALL_TYPE}")"
  check "nd-manager answers" nd-manager status
  check "netdata is the same command" netdata status
  netdata -V > /tmp/out 2>&1
  report "'netdata -V' says why it has no version" "$(($? != 1))" "$(cat /tmp/out)"
  check "logrotate accepts its file" logrotate -d /etc/logrotate.d/netdata
  check "systemd accepts the units" units_are_right
}
users_exist() {
  id netdata && id netdata-fetch || return 1
  # nd-manager refuses to download as a user that shares its number or its group with another account.
  local user group
  user=$(id -u netdata-fetch)
  group=$(id -g netdata-fetch)
  [ "$(id -G netdata-fetch)" = "${group}" ] && [ "$(id -gn netdata-fetch)" = netdata-fetch ] &&
    [ "$(getent passwd | cut -d: -f3 | grep -cx "${user}")" = 1 ] &&
    [ "$(getent passwd | cut -d: -f4 | grep -cx "${group}")" = 1 ] &&
    [ "$(getent group | cut -d: -f3 | grep -cx "${group}")" = 1 ] && [ -z "$(getent group netdata-fetch | cut -d: -f4)" ]
}
units_are_right() {
  systemd-analyze verify /usr/lib/systemd/system/netdata*.service /usr/lib/systemd/system/netdata-updater.timer 2>&1 |
    grep -i netdata | grep -v "Command .*man\|Unknown lvalue '\(LogNamespace\|WatchdogSignal\)'" > /tmp/verify
  cat /tmp/verify
  [ ! -s /tmp/verify ]
}

case_fresh-forbidden() { # clean deb
  printf '#!/bin/sh\nexit 101\n' > /usr/sbin/policy-rc.d
  chmod +x /usr/sbin/policy-rc.d
  offer new
  get install
  same "it does not run" inactive "$(property ActiveState)"
  same "it starts with the system" enabled "$(enabled)"
}

case_fresh-masked() { # clean deb rpm
  systemctl mask netdata.service 2> /dev/null
  offer new
  allowed_output='is masked\|preset failed' get install
  same "it stays masked" "masked inactive" "$(enabled) $(property ActiveState)"
}

case_fresh-preset() { # clean deb rpm
  mkdir -p /etc/systemd/system-preset
  echo 'disable netdata.service' > /etc/systemd/system-preset/00-test.preset
  offer new
  get install
  same "the administrator's preset decides" disabled "$(enabled)"
}

case_fresh-static-user() { # clean deb rpm
  # The users of systems without systemd-sysusers.
  mv "$(command -v systemd-sysusers)" /root/
  offer new
  allowed_output='sysusers\|lua script failed\|transfiletriggerin' get install
  check "the users exist" users_exist
  same "their homes" "/var/lib/netdata /nonexistent" \
    "$(getent passwd netdata | cut -d: -f6) $(getent passwd netdata-fetch | cut -d: -f6)"
  same "nobody can log in" 2 "$(getent passwd netdata netdata-fetch | grep -c nologin)"
}

case_no-systemd() { # nothing deb rpm
  offer new
  get install
  only_new_packages "${new}"
  check "the users exist" users_exist
  # In images it is the last command that starts it.
  same "nothing runs" "" "$(pgrep nd-manager)"
  check "there is no init script beside systemd" test ! -e /etc/init.d/netdata
  timeout -s TERM 5 nd-manager run -D > /tmp/out 2>&1
  report "nd-manager runs without systemd" "$(($? == 124 || $? == 0 ? 0 : 1))" "$(tail -1 /tmp/out)"
  get remove
  check "the store is gone" test ! -e "${state}"
}

another_init() { # Debian with another init than systemd
  rm /sbin/init
  # invoke-rc.d does nothing if there is neither an init nor somebody who allows it.
  printf '#!/bin/sh\nexit 0\n' > /usr/sbin/policy-rc.d
  chmod +x /usr/sbin/policy-rc.d
}
case_init-script() { # nothing deb
  another_init
  offer new
  get install
  same "nothing runs" "" "$(pgrep -x nd-manager)"
  check "the init script starts it" /etc/init.d/netdata start
  within 10 pgrep -x nd-manager > /dev/null
  report "it runs" $?
  check "its status" /etc/init.d/netdata status
  check "a second start changes nothing" /etc/init.d/netdata start
  same "there is one" 1 "$(pgrep -x -c nd-manager)"
  local old
  old=$(pgrep -x nd-manager)
  offer newer
  get upgrade
  within 10 pgrep -x nd-manager > /dev/null
  fails [ "$(pgrep -x nd-manager)" = "${old}" ]
  report "an upgrade restarts it" $? "${old} -> $(pgrep -x nd-manager)"
  get remove
  same "the removal stops it" "" "$(pgrep -x nd-manager)"
  with 0 apt-get purge -y -q netdata
  check "the init script is gone" test ! -e /etc/init.d/netdata
}
case_init-upgrade() { # old-nothing deb
  another_init
  /etc/init.d/netdata start > /dev/null 2>&1
  within 60 agent_answers
  report "the old Agent runs" $?
  offer new
  get upgrade
  only_new_packages "${new}"
  within 20 pgrep -x nd-manager > /dev/null
  report "nd-manager runs" $?
  same "the old Agent does not" "" "$(old_agents)"
  check "nd-manager can see that the change is not complete" test -s "${before}"
  connect
  within 60 test ! -e "${before}"
  report "nd-manager completes it" $? "$(tail -1 /var/log/netdata-manager.log)"
  within 30 release_answers
  report "the new Agent answers" $?
}

case_upgrade() { # old deb rpm
  upgraded get upgrade
}
case_upgrade-all() { # old deb rpm
  case ${manager} in
    apt) upgraded with 0 apt-get upgrade -y -q ;;
    dnf) upgraded with 0 dnf upgrade -y ;;
    zypper) upgraded with 0 zypper -n update ;;
  esac
}
case_upgrade-dist() { # old deb rpm
  case ${manager} in
    apt) upgraded with 0 apt-get dist-upgrade -y -q ;;
    dnf) upgraded with 0 dnf distro-sync -y ;;
    zypper) upgraded with 0 zypper -n dist-upgrade ;;
  esac
}
case_upgrade-apt() { # old deb
  upgraded with 0 apt upgrade -y
}
case_upgrade-automatic() { # old deb rpm
  case ${manager} in
    apt)
      echo 'Unattended-Upgrade::Origins-Pattern { "site="; };' > /etc/apt/apt.conf.d/60test
      upgraded with 0 unattended-upgrade -v
      ;;
    dnf)
      if [ -e /etc/dnf/automatic.conf ]; then
        sed -i 's/^apply_updates.*/apply_updates = yes/; s/^random_sleep.*/random_sleep = 0/' /etc/dnf/automatic.conf
      else
        printf '[commands]\napply_updates = yes\nrandom_sleep = 0\n' > /etc/dnf/automatic.conf
      fi
      upgraded with 0 dnf-automatic
      ;;
    zypper) echo "ok   zypper has no such service" ;;
  esac
}
case_upgrade-updater() { # old deb rpm
  # The script of the earlier package runs while its package is replaced. It asks before a new major version.
  use_the_agent
  local old
  old=$(pid)
  offer new
  with any env NETDATA_ASSUME_REMOTE_FILES_ARE_PRESENT=1 "${updater}" --not-running-from-cron --non-interactive
  tail -4 /tmp/log
  if [ "$(version_of netdata)" != "${new}" ]; then
    echo "NETDATA_ACCEPT_MAJOR_VERSIONS='1 2 ${new%%.*}'" >> /etc/netdata/netdata-updater.conf
    user_files > /tmp/user-files
    with any env NETDATA_ASSUME_REMOTE_FILES_ARE_PRESENT=1 "${updater}" --not-running-from-cron --non-interactive
    tail -4 /tmp/log
  fi
  only_new_packages "${new}"
  in_between "${old}"
  complete_migration enabled
  nothing_lost
  updates_are on
}

case_waiting() { # old deb rpm
  # Until the new release is there, which can take long: the new unit has a watchdog that the old Agent does not know.
  use_the_agent
  local old
  old=$(pid)
  offer new
  get upgrade
  systemctl daemon-reload
  sleep 80
  same "the old Agent still runs" "${old} netdata 0" "$(pid) $(program) $(property NRestarts)"
  check "it answers" agent_answers
  # A fix for the migration has to replace the one that waits.
  local waits
  waits=$(systemctl show --value -p MainPID netdata-migrate.service)
  offer newer
  get upgrade
  same "an update of the package leaves the old Agent alone" "${old}" "$(pid)"
  fails [ "$(systemctl show --value -p MainPID netdata-migrate.service)" = "${waits}" ]
  report "the migration is that of the new package" $? "${waits}"
  complete_migration enabled
  same "the watchdog is on again" 1min "$(property WatchdogUSec)"
}

case_disabled() { # old deb rpm
  use_the_agent
  systemctl disable --now netdata.service 2> /dev/null
  user_files > /tmp/user-files
  offer new
  get upgrade
  same "the package does not start it" inactive "$(property ActiveState)"
  connect
  within 60 migrated
  report "the migration ends" $?
  same "it stays off" "disabled inactive" "$(enabled) $(property ActiveState)"
  nothing_lost
}
case_stopped() { # old deb rpm
  use_the_agent
  systemctl stop netdata.service
  user_files > /tmp/user-files
  offer new
  get upgrade
  same "the package does not start it" inactive "$(property ActiveState)"
  check "without an Agent there is no guard" test ! -e "${guard}"
  complete_migration enabled
  nothing_lost
}
case_masked() { # old deb rpm
  use_the_agent
  systemctl mask --now netdata.service 2> /dev/null
  user_files > /tmp/user-files
  offer new
  allowed_output='is masked\|preset failed' get upgrade
  connect
  within 60 migrated
  report "the migration ends" $?
  same "it stays masked" "masked inactive" "$(enabled) $(property ActiveState)"
  nothing_lost
}
case_updates-off() { # old deb rpm
  use_the_agent
  "${updater}" --disable-auto-updates > /dev/null 2>&1
  offer new
  get upgrade
  updates_are off
  same "no job is left" "" "$(ls /etc/cron.daily /etc/cron.d | grep netdata)"
  complete_migration enabled
  configuration_is 'updates: package'
}
case_updates-timer() { # old deb rpm
  use_the_agent
  "${updater}" --disable-auto-updates > /dev/null 2>&1
  "${updater}" --enable-auto-updates systemd > /dev/null 2>&1
  same "the timer runs" "enabled active" "$(enabled netdata-updater.timer) $(property ActiveState netdata-updater.timer)"
  offer new
  get upgrade
  same "it still does" "enabled active" "$(enabled netdata-updater.timer) $(property ActiveState netdata-updater.timer)"
  updates_are on
  complete_migration enabled
  configuration_is 'updates: true'
}

# What stops the new unit from working: see decision D52.
use_drop_in() { # NAME TEXT
  mkdir -p /etc/systemd/system/netdata.service.d
  printf '[Service]\n%b\n' "$2" > "/etc/systemd/system/netdata.service.d/$1.conf"
  systemctl daemon-reload
}
corrections() { sed -n '/^\[Service\]/,$ { /^\[\|^#/d; p }' /etc/systemd/system/netdata.service.d/*zz-nd-manager.conf 2> /dev/null; }
case_drop-ins() { # old deb rpm
  use_the_agent
  cp "$(property FragmentPath)" /tmp/old.service
  use_drop_in mine 'User=netdata\nCapabilityBoundingSet=CAP_DAC_READ_SEARCH\nLimitNOFILE=4243\nEnvironment=MINE=1'
  local name text
  offer new
  get upgrade
  complete_migration enabled
  configuration_is 'updates: true'
  check "the user of the Agent is the one of before" fails grep '^user:' /etc/netdata-manager/config.yaml
  same "nd-manager runs as root" root "$(stat -c %U "/proc/$(pid)")"
  same "the Agent does not" netdata "$(stat -c %U "/proc/$(cat /opt/t/agent/pid)")"
  same "only the settings that do not work are put back" "User=root" "$(corrections | head -1)"
  same "the others count" "4243 MINE=1" "$(property LimitNOFILE) $(property Environment | tr ' ' '\n' | grep MINE)"
  corrections

  # One by one, with a migration that has only this to do. The Agent of the tests writes to /opt/t.
  while IFS='|' read -r name text; do
    rm -f /etc/systemd/system/netdata.service.d/*
    systemctl daemon-reload
    # It starts more often here than systemd allows.
    systemctl reset-failed netdata.service
    systemctl restart netdata.service
    use_drop_in mine "${text}"
    echo "# again" > "${before}"
    with 0 nd-manager migrate
    systemctl reset-failed netdata.service
    systemctl restart netdata.service > /tmp/check 2>&1
    report "${name}: it starts" $? "$(corrections | tr '\n' ' ')$(cat /tmp/check)"
    within 20 release_answers
    report "${name}: the Agent answers" $? "$(program)"
    nd-manager status | grep -i 'read-only\|cannot'
    [ "${name}" = harmless ] || continue
    same "no other setting is touched" "" "$(corrections)"
  done << 'END'
harmless|NoNewPrivileges=no\nMemoryMax=1G\nNice=5\nRestart=always\nExecStartPre=/bin/true
another program|Type=simple\nExecStart=\nExecStart=/opt/netdata/usr/sbin/netdata -P /run/netdata/netdata.pid -D
a wrapper of netdata|ExecStart=\nExecStart=/usr/bin/nice /usr/sbin/netdata -D
a forking unit|Type=forking\nExecStart=\nExecStart=/usr/local/bin/start-netdata
a user|User=netdata\nAmbientCapabilities=CAP_DAC_READ_SEARCH
capabilities|CapabilityBoundingSet=\nCapabilityBoundingSet=CAP_DAC_READ_SEARCH CAP_SYS_PTRACE
a strict system|ProtectSystem=strict\nReadWritePaths=/var/lib/netdata /var/cache/netdata /var/log/netdata -/opt/t
END

  # A copy of the unit of before.
  rm -f /etc/systemd/system/netdata.service.d/*
  cp /tmp/old.service /etc/systemd/system/netdata.service
  systemctl daemon-reload
  systemctl reset-failed netdata.service
  echo "# again" > "${before}"
  with 0 nd-manager migrate
  grep '^Look at' /tmp/log
  systemctl restart netdata.service
  within 20 release_answers
  report "a copy of the old unit: the Agent answers" $? "$(program), $(corrections | tr '\n' ' ')"
  same "it can still write its releases" 0 "$(nsenter -t "$(pid)" -m touch "${state}/x"; echo $?)"
  rm -f "${state}/x" /etc/systemd/system/netdata.service

  # They must not stay behind for a package without nd-manager.
  use_drop_in mine 'User=netdata'
  echo "# again" > "${before}"
  nd-manager migrate > /dev/null
  check "there are corrections" test -n "$(corrections)"
  get remove
  same "the removal takes them away" mine.conf "$(ls /etc/systemd/system/netdata.service.d)"
}

# The settings of the Agent that name what has moved, or another user.
case_settings() { # old deb rpm
  use_the_agent
  systemctl stop netdata.service
  useradd --system --no-create-home monitor
  chown -R monitor /var/lib/netdata /var/cache/netdata /var/log/netdata
  {
    echo '[global]'
    echo '  run as user = monitor'
    echo '[directories]'
    echo '  plugins = "/usr/libexec/netdata/plugins.d" "/etc/netdata/custom-plugins.d"'
    echo '  web = /usr/share/netdata/web'
    echo '  log = /var/log/netdata'
  } >> /etc/netdata/netdata.conf
  cp -p /etc/netdata/netdata.conf /tmp/netdata.conf
  echo 'exec: /usr/libexec/netdata/plugins.d/mine.sh' > /etc/netdata/health.d/exec.conf
  systemctl start netdata.service
  offer new
  get upgrade
  complete_migration enabled
  configuration_is 'user: "monitor"'
  same "the Agent runs as this user" monitor "$(stat -c %U "/proc/$(cat /opt/t/agent/pid)")"
  same "the old defaults are comments" "2 0" \
    "$(grep -c '^#  \(plugins\|web\) = ' /etc/netdata/netdata.conf) $(grep -c '^  \(plugins\|web\) = ' /etc/netdata/netdata.conf)"
  same "the rest is the same" "" "$(sed '/^# nd-manager migrate: /d; s/^#  \(plugins\|web\) /  \1 /' /etc/netdata/netdata.conf | diff - /tmp/netdata.conf)"
  check "a copy is there" cmp /tmp/netdata.conf /etc/netdata/netdata.conf.before-nd-manager
  journalctl -o cat -u netdata-migrate.service > /tmp/told
  check "a path in a file of the user is told" grep 'Look at /etc/netdata/health.d/exec.conf:1' /tmp/told
}

# The system starts again in the middle. run-package.sh does that when a case ends with 75.
case_restart() { # old deb rpm
  if [ ! -e /var/tmp/restarted ]; then
    use_the_agent
    offer new
    get upgrade
    in_between "$(pid)"
    cp /tmp/user-files /var/tmp/user-files
    touch /var/tmp/restarted
    [ "${failed}" -ne 0 ] || exit 75
    return
  fi
  cp /var/tmp/user-files /tmp/
  within 30 manager_runs
  report "nd-manager runs" $? "$(program)"
  check "the change is not complete" test -e "${before}"
  check "the service has started the migration" active netdata-migrate.service
  nd-manager status > /tmp/out
  check "status says so" grep '^Migration' /tmp/out
  check "nobody made another Agent of it" fails pgrep -x netdata
  complete_migration enabled
  nothing_lost
}

case_held() { # old deb rpm
  use_the_agent
  local old
  old=$(pid)
  offer new
  case ${manager} in
    apt)
      apt-mark hold netdata > /dev/null
      with 0 apt-get upgrade -y -q
      with 0 apt-get dist-upgrade -y -q
      ;;
    dnf)
      dnf versionlock add netdata > /dev/null 2>&1
      with any dnf upgrade -y
      ;;
    zypper)
      zypper -n addlock netdata > /dev/null
      with any zypper -n update
      ;;
  esac
  same "it stays" "2.13.1" "$(version_of netdata | sed 's/+.*//')"
  same "no package changed" "" "$(packages | grep " ${new}\$")"
  same "the Agent runs" "${old}" "$(pid)"
  check "nothing is prepared" test ! -e "${before}" -a ! -e "${guard}"
}

case_disk-full() { # old deb rpm
  use_the_agent
  # The upgrade makes room in most places, because it deletes the much larger earlier packages first. Not here.
  local old full=/usr/lib/sysusers.d
  old=$(pid)
  offer new
  mkdir /mnt/full
  mount -t tmpfs -o size=1m tmpfs /mnt/full
  cp -a "${full}/." /mnt/full/
  cat /dev/zero > /mnt/full/fill 2> /dev/null
  mount --bind /mnt/full "${full}"
  case ${manager} in
    apt) with 100 apt-get --only-upgrade install -y -q netdata ;;
    dnf) with 1 dnf upgrade -y netdata ;;
    zypper) with any zypper -n update netdata ;;
  esac
  grep -m 1 'No space' /tmp/log
  # The script of the earlier DEB restarts it when an upgrade was given up.
  within 30 agent_answers
  report "the Agent runs" $? "${old} -> $(pid)"
  same "it can be restarted" 0 "$(systemctl restart netdata.service > /dev/null 2>&1; echo $?)"
  check "nothing is prepared" test ! -e "${before}" -a ! -e "${guard}"
  umount "${full}" 2> /dev/null || umount -l "${full}"
  old=$(pid)
  if [ ${manager} = apt ]; then with 0 apt-get -f install -y -q; fi
  get upgrade
  only_new_packages "${new}"
  in_between "${old}"
  complete_migration enabled
  nothing_lost
}

case_back() { # old deb rpm
  use_the_agent
  offer new
  get upgrade
  [ "${1:-}" = early ] || complete_migration enabled
  case ${manager} in
    # The old packages want each other in exactly this version, so all go back at once.
    apt) with 0 apt-get install -y -q --allow-downgrades $(cd /old && for file in *.deb; do
      name=${file%%_*}
      [ -z "$(version_of "${name}")" ] || echo "${name}=$(dpkg-deb -f "${file}" Version)"
    done) ;;
    dnf) with 0 dnf downgrade -y netdata-2.13.1 ;;
    zypper) with 0 zypper -n install --oldpackage netdata=2.13.1 ;;
  esac
  cp /tmp/log /tmp/log.back
  same "the old version is back" 2.13.1 "$(version_of netdata | sed 's/+.*//')"
  within 60 agent_answers
  report "the old Agent runs" $? "$(program)"
  same "it is the old program" netdata "$(program)"
  same "it starts with the system" enabled "$(enabled)"
  check "nothing is pending" migrated
  if [ "${1:-}" != early ]; then
    check "the message about the releases" grep "rm -rf ${state}" /tmp/log.back
    check "they are still there" test -d "${state}/store/current/"
  fi
  nothing_lost
  updates_are on
  with 0 systemctl restart netdata.service
  # And again.
  get upgrade
  only_new_packages "${new}"
  complete_migration enabled
  nothing_lost
}
case_back-early() { # old deb rpm
  # While the migration still runs.
  case_back early
}

case_remove() { # old deb rpm
  use_the_agent
  offer new
  get upgrade
  complete_migration enabled
  withdraw_old
  get remove
  cp /tmp/log /tmp/log.remove
  same "it is gone" "" "$(version_of netdata)"
  same "nothing runs" "" "$(all_running)"
  check "the store is deleted" test ! -e "${state}"
  check "the user hears of it" grep "deleted the downloaded releases" /tmp/log.remove
  nothing_lost
  same "no job is left" "" "$(ls /etc/cron.daily /etc/cron.d | grep netdata)"
  same "no unit is left" "" "$(systemctl list-unit-files 'netdata*' --no-legend | grep -v masked)"
  get install
  if [ ${format} = rpm ]; then systemctl start netdata.service; fi
  same "it can be installed again" "enabled nd-manager" "$(enabled) $(program)"
  check "no migration is pending" migrated
  nothing_lost
}

case_purge() { # old deb
  use_the_agent
  offer new
  get upgrade
  complete_migration enabled
  withdraw_old
  mkdir -p /etc/netdata-manager
  with 0 apt-get purge -y -q netdata 'netdata-plugin-*' netdata-user netdata-dashboard
  grep '^netdata:' /tmp/log
  same "nothing is left of the packages" "" "$(packages | grep -v user | tr '\n' ' ')"
  for path in /var/lib/netdata /var/cache/netdata "${state}" /etc/netdata-manager; do
    check "${path} is gone" test ! -e "${path}"
  done
  # Not netdata.conf: for dpkg it is a configuration file of the earlier package, and a purge deletes those.
  check "the files of the user stay" test -e /etc/netdata/health.d/mine.conf
  check "the logs stay" test -d /var/log/netdata
  same "dpkg-statoverride has nothing" "" "$(dpkg-statoverride --list | grep netdata)"
  same "no unit is left" "" "$(systemctl list-unit-files 'netdata*' --no-legend | tr -s ' ')"
  same "no job is left" "" "$(ls /etc/cron.daily /etc/cron.d | grep netdata)"
  get install
  same "it can be installed again" "enabled nd-manager" "$(enabled) $(program)"
}

case_purge-rest() { # old deb
  # 'apt autoremove --purge' and a purge of what is left of the old packages must not touch the state.
  use_the_agent
  offer new
  get upgrade
  complete_migration enabled
  with 0 apt-get autoremove --purge -y -q
  packages | grep -v ' netdata ' | cut -d ' ' -f 2 > /tmp/rest
  if [ -s /tmp/rest ]; then with 0 xargs dpkg --purge < /tmp/rest; fi
  same "only one package is left" "installed netdata ${new}" "$(packages)"
  nothing_lost
  check "the user is still there" id netdata
  same "it runs" nd-manager "$(program)"
}

case_newer() { # clean deb rpm
  offer new
  get install
  systemctl start netdata.service
  local old
  old=$(pid)
  offer newer
  get upgrade
  only_new_packages "${newer}"
  within 20 manager_runs
  report "nd-manager runs" $?
  fails [ "$(pid)" = "${old}" ]
  report "it is the new one" $? "${old} -> $(pid)"
  check "no migration is pending" migrated
  systemctl stop netdata.service
  case ${manager} in
    apt) with 0 apt-get install --reinstall -y -q netdata ;;
    dnf) with 0 dnf reinstall -y netdata ;;
    zypper) with 0 zypper -n install --force netdata ;;
  esac
  same "a stopped service stays stopped" inactive "$(property ActiveState)"
}

# With STATIC the real one.
case_static() { # clean deb rpm
  local old id
  if [ -e /static.run ]; then
    mkdir -p /opt/netdata/etc/netdata
    printf '[plugins]\n    ebpf = no\n    ebpf-go = no\n[directories]\n    cache = /opt/netdata/var/cache/netdata\n' > /opt/netdata/etc/netdata/netdata.conf
    sh /static.run --quiet --accept -- --disable-telemetry > /tmp/log 2>&1
    report "the static installation" $? "$(tail -1 /tmp/log)"
    within 60 agent_answers
    report "its Agent answers" $?
    within 30 test -s /opt/netdata/var/lib/netdata/registry/netdata.public.unique.id
    # As kickstart does it.
    /opt/netdata/usr/libexec/netdata/netdata-updater.sh --enable-auto-updates > /tmp/log 2>&1
    report "daily updates are on" $? "$(tail -1 /tmp/log)"
    # Something that can be seen in the metrics of later.
    sleep 20
  else
    mkdir -p /opt/netdata/bin/srv /opt/netdata/etc/netdata
    mkdir -p /opt/netdata/var/lib/netdata/registry /opt/netdata/var/cache/netdata /opt/netdata/var/log/netdata
    cp "$(command -v sleep)" /opt/netdata/bin/srv/netdata
    printf '#!/bin/sh\nexec /opt/netdata/bin/srv/netdata 1000\n' > /opt/netdata/bin/netdata
    chmod +x /opt/netdata/bin/netdata
    echo 0-1-2-3 > /opt/netdata/var/lib/netdata/registry/netdata.public.unique.id
    printf '[directories]\n    cache = /opt/netdata/var/cache/netdata\n' > /opt/netdata/etc/netdata/netdata.conf
    printf '[Service]\nExecStart=/opt/netdata/bin/netdata\n[Install]\nWantedBy=multi-user.target\n' > /usr/lib/systemd/system/netdata.service
    printf '/opt/netdata/var/log/netdata/*.log {\n  daily\n}\n' > /etc/logrotate.d/netdata
    systemctl daemon-reload
    systemctl enable --now netdata.service 2> /dev/null
  fi
  mkdir -p /opt/netdata/etc/netdata/health.d
  echo 'alarm: mine' > /opt/netdata/etc/netdata/health.d/mine.conf
  echo '# token' > /opt/netdata/etc/netdata/claim.conf
  chmod 0640 /opt/netdata/etc/netdata/claim.conf
  id=$(cat /opt/netdata/var/lib/netdata/registry/netdata.public.unique.id)
  ls -l /etc/cron.daily | grep netdata
  old=$(pid)
  offer new
  get install
  same "the static Agent goes on" "${old} active" "$(pid) $(property ActiveState)"
  same "what the migration finds" "static /opt/netdata" "$(grep -v '^#' "${before}")"
  check "it was started" active netdata-migrate.service
  complete_migration enabled
  journalctl -o cat -u netdata-migrate.service | grep -v '^nd-manager: \|^no source'
  same "the identity" "${id}" "$(cat /var/lib/netdata/registry/netdata.public.unique.id)"
  same "the files of the user" "alarm: mine # token 640" \
    "$(cat /etc/netdata/health.d/mine.conf /etc/netdata/claim.conf | tr '\n' ' ')$(stat -c %a /etc/netdata/claim.conf)"
  check "the directory that has moved is a comment" grep -qx '#    cache = /opt/netdata/var/cache/netdata' /etc/netdata/netdata.conf
  same "the owners" "netdata 770 netdata 755 netdata 755 root 755" \
    "$(stat -c '%U %a' /var/lib/netdata /var/cache/netdata /var/log/netdata /etc/netdata | tr '\n' ' ' | sed 's/ $//')"
  same "logs are rotated in the new place" "0" "$(grep -c /opt/netdata /etc/logrotate.d/netdata)"
  check "the way back is there" test -s /opt/netdata/var/lib/netdata/registry/netdata.public.unique.id
  no_privileged_files
  if [ -e /static.run ]; then
    updates_are on
    same "the job is that of the package" "${updater}" "$(readlink -f /etc/cron.daily/netdata-updater)"
    same "no link leads there" "" "$(find /etc /usr -lname '/opt/netdata/*' 2> /dev/null)"
    # Everything but what the Agents write all the time.
    (cd /opt/netdata/etc/netdata && find . -type f ! -name edit-config ! -name '.install-type' ! -name .environment ! -name netdata.conf -exec cmp {} /etc/netdata/{} \;) > /tmp/differ 2>&1
    same "the configuration is complete" "" "$(head -5 /tmp/differ)"
    if [ -d /real ]; then history_is_there; fi
    configuration_is 'updates: true'
  fi
}
# The new Agent has metrics from before the change.
history_is_there() {
  local change points
  change=$(date -d "$(journalctl -o short-iso -u netdata-migrate.service | grep 'Stopping the earlier' | cut -d ' ' -f 1)" +%s)
  within 60 agent_answers
  curl -s "http://localhost:19999/api/v1/data?chart=system.cpu&after=-600&points=600&format=csv&options=seconds" > /tmp/history
  # Seconds without data are in it too, as zero or null.
  points=$(awk -F , -v change="${change:-0}" 'NR > 1 && $1 + 0 < change { for (i = 2; i <= NF; i++) if ($i + 0 > 0) { n++; break } } END { print n + 0 }' /tmp/history)
  [ "${points}" -ge 10 ]
  report "metrics from before the change" $? "${points} seconds of $(($(date +%s) - ${change:-0})) s ago, $(sed -n 3p /tmp/history | cut -c 1-60)"
}

case_distribution() { # distribution deb rpm
  within 60 test -s /var/lib/netdata/registry/netdata.public.unique.id
  report "the Agent of the distribution runs" $? "$(packages | tr '\n' ' ')"
  local id old
  id=$(cat /var/lib/netdata/registry/netdata.public.unique.id)
  old=$(pid)
  echo cache > /var/cache/netdata/marker
  offer new
  case ${manager} in
    # For 'upgrade' and 'dist-upgrade' apt keeps the packages of the distribution, because they would have to go.
    apt) get install ;;
    *) with 0 dnf upgrade -y ;;
  esac
  only_new_packages "${new}"
  if [ ${format} = rpm ]; then
    same "the old Agent goes on" "${old} netdata" "$(pid) $(program)"
  else
    same "its own script stopped the old Agent" inactive "$(property ActiveState)"
  fi
  check "the names of the old packages are known" grep '^netdata ' "${before}"
  complete_migration enabled
  same "the configuration has no other user" "" "$(grep '^user:' /etc/netdata-manager/config.yaml)"
  same "no directory of before is set" "" "$(grep -E '^[^#]*(/usr/lib/netdata|/usr/share/netdata)' /etc/netdata/netdata.conf)"
  if [ ${format} = deb ]; then
    # shellcheck disable=SC2046
    with 0 dpkg --purge $(packages | sed -n 's/^config-files \([^ ]*\) .*/\1/p')
  fi
  same "the identity" "${id}" "$(cat /var/lib/netdata/registry/netdata.public.unique.id)"
  same "the metrics" cache "$(cat /var/cache/netdata/marker)"
  check "the user is still there" id netdata
}

case_edit-config() { # clean deb rpm
  offer new
  get install
  local stock=${state}/store/releases/test/usr/lib/netdata/conf.d
  mkdir -p "${stock}/health.d"
  echo '# stock' > "${stock}/health.d/cpu.conf"
  ln -s releases/test "${state}/store/current"
  # As left by an earlier version.
  mkdir -p /usr/lib/netdata/conf.d/health.d
  echo '# wrong' > /usr/lib/netdata/conf.d/health.d/cpu.conf
  (cd /etc/netdata && EDITOR=true ./edit-config health.d/cpu.conf) > /tmp/out 2>&1
  report "edit-config works" $? "$(tail -1 /tmp/out)"
  same "it takes the file of the active release" "# stock" "$(cat /etc/netdata/health.d/cpu.conf)"
}

case_updater() { # clean deb rpm
  offer new
  get install
  systemctl start netdata.service
  with 0 "${updater}" --not-running-from-cron
  same "it is silent when there is nothing to do" "" "$(cat /tmp/log)"
  offer newer
  with 0 "${updater}" --not-running-from-cron
  same "it is silent when it works" "" "$(cat /tmp/log)"
  same "it updated the package" "${newer}" "$(version_of netdata)"
  for type in systemd interval crontab; do
    with 0 "${updater}" --enable-auto-updates "${type}"
    updates_are on
    with 0 "${updater}" --disable-auto-updates
    updates_are off
  done
  with 0 "${updater}" --enable-auto-updates
  check "cron.daily has it" test -x /etc/cron.daily/netdata-updater
}
case_updater-major() { # clean deb rpm
  offer new
  get install
  # A newer major version is not accepted: the versions here have the same, so the gate gets another one.
  sed -i "s/^  case \" ${new%%.*} /  case \" 1 /" "${updater}"
  offer newer
  with 1 "${updater}" --not-running-from-cron
  check "it says what to do" grep "NETDATA_ACCEPT_MAJOR_VERSIONS='${newer%%.*}'" /tmp/log
  same "the package stays" "${new}" "$(version_of netdata)"
  echo "NETDATA_ACCEPT_MAJOR_VERSIONS='${newer%%.*}'" > /etc/netdata/netdata-updater.conf
  with 0 "${updater}" --not-running-from-cron
  same "it was accepted" "${newer}" "$(version_of netdata)"
}

# Real signed releases, and the real Agent in them. It is not in 'list': see REAL in run-package.sh.
case_releases() { # old
  local store=${state}/store old id
  use_the_agent
  id=$(cat /var/lib/netdata/registry/netdata.public.unique.id)
  # Something that can be seen in the metrics of later.
  sleep 20
  offer new
  get upgrade
  in_between "$(pid)"
  complete_migration enabled
  within 60 agent_answers
  report "the Agent of the release answers" $? "$(netdata -V 2>&1)"
  same "it is from the store" 0 "$(pgrep -x netdata | while read -r p; do readlink "/proc/${p}/exe"; done | grep -vc "^${store}/releases/")"
  same "the identity" "${id}" "$(cat /var/lib/netdata/registry/netdata.public.unique.id)"
  components_as_before
  configuration_is 'updates: true'
  no_privileged_files
  history_is_there
  nothing_lost
  check "netdatacli" netdatacli ping
  (cd /etc/netdata && EDITOR=true ./edit-config health.d/cpu.conf) > /tmp/out 2>&1
  report "edit-config works" $? "$(tail -1 /tmp/out)"

  local release
  release=$(readlink -f "${store}/current")
  with 0 nd-manager update --from /real/layout-1
  fails [ "$(readlink -f "${store}/current")" = "${release}" ]
  report "it is another release" $? "$(basename "$(readlink -f "${store}/current")")"
  within 60 agent_answers
  report "the Agent of the next release answers" $? "$(netdata -V 2>&1)"

  old=$(pid)
  offer newer
  get upgrade
  same "the package has the newer version" "${newer}" "$(version_of netdata)"
  within 60 agent_answers
  report "the Agent answers after an update of the package" $? "$(netdata -V 2>&1)"
  fails [ "$(pid)" = "${old}" ]
  report "with the new nd-manager" $? "${old} -> $(pid)"
  same "nothing failed" "success 0" "$(property Result) $(property NRestarts)"

  get remove
  cp /tmp/log /tmp/log.remove
  grep '^netdata:' /tmp/log.remove
  same "nothing runs" "" "$(all_running)"
  check "the store is deleted" test ! -e "${state}"
  same "the identity" "${id}" "$(cat /var/lib/netdata/registry/netdata.public.unique.id)"
}

# ---------------------------------------------------------------------------------------------------------------------

# NAME NEEDS FORMAT...
cases() { sed -n 's/^case_\([a-z-]*\)() { # \(.*\)/\1 \2/p' "$0"; }

case "${1:-}" in
  list) cases | awk -v format="$2" '{ for (i = 3; i <= NF; i++) if ($i == format) print $1 }' ;;
  needs)
    needs=$(cases | awk -v name="$2" '$1 == name { print $2 }')
    [ -n "${needs}" ] || { echo "there is no case '$2'" >&2; exit 1; }
    echo "${needs}"
    ;;
  run)
    echo "== $2"
    without_network
    if [ "$(cat /proc/1/comm)" = systemd ]; then
      within 60 test -S /run/systemd/private
      systemctl is-system-running --wait > /dev/null 2>&1
    fi
    prepare_manager
    "case_$2"
    if [ "${failed}" -ne 0 ]; then
      echo "-- the last output of the package manager"
      tail -25 /tmp/log
      echo "-- journal"
      journalctl -b --no-pager -o short-monotonic -u 'netdata*' 2> /dev/null | tail -25
    fi
    echo "$2: ${failed} checks failed, ${SECONDS} s"
    exit $((failed > 0))
    ;;
  *)
    echo "usage: package-checks.sh list FORMAT | needs CASE | run CASE" >&2
    exit 2
    ;;
esac
