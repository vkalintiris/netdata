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
hold=/run/hold-migration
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

stand_in() {
  # nd-manager has no 'migrate' yet.
  mkdir -p /etc/systemd/system/netdata-migrate.service.d
  printf '[Service]\nExecStart=\nExecStart=/bin/sh /tests/migrate-stand-in.sh\n' \
    > /etc/systemd/system/netdata-migrate.service.d/stand-in.conf
  systemctl daemon-reload
}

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
  same "the package with the repository is none of them" "" "$(grep repo "${before}")"
  systemctl restart netdata.service > /tmp/check 2>&1
  report "nobody can restart it" "$(($? == 0))" "$(head -1 /tmp/check)"
  systemctl daemon-reload
  same "a reload does not touch it" "$1 active" "$(pid) $(property ActiveState)"
}
complete_migration() { # EXPECTED_ENABLED
  rm -f "${hold}"
  within 60 migrated
  report "the migration ends" $? "$(journalctl -o cat -n 1 -u netdata-migrate.service)"
  within 30 manager_runs
  report "nd-manager runs" $? "$(program)"
  same "the service is $1" "$1" "$(enabled)"
  same "one program at a time" "" "$(pgrep -x netdata)"
  same "no restart by systemd" 0 "$(property NRestarts)"
}
upgraded() { # COMMAND...: an upgrade by any way that people use
  local old
  use_the_agent
  # A file that the administrator and the package both have.
  echo '# mine' >> /etc/logrotate.d/netdata
  old=$(pid)
  touch "${hold}"
  offer new
  "$@"
  only_new_packages "${new}"
  check "the users exist" users_exist
  in_between "${old}"
  complete_migration enabled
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
  same "the old Agent does not" "" "$(pgrep -x netdata)"
  check "nd-manager can see that the change is not complete" test -s "${before}"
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
  touch "${hold}"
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
  touch "${hold}"
  offer new
  get upgrade
  systemctl daemon-reload
  sleep 80
  same "the old Agent still runs" "${old} netdata 0" "$(pid) $(program) $(property NRestarts)"
  check "it answers" agent_answers
  complete_migration enabled
  same "the watchdog is on again" 1min "$(property WatchdogUSec)"
}

case_disabled() { # old deb rpm
  use_the_agent
  systemctl disable --now netdata.service 2> /dev/null
  user_files > /tmp/user-files
  touch "${hold}"
  offer new
  get upgrade
  same "the package does not start it" inactive "$(property ActiveState)"
  rm "${hold}"
  within 30 migrated
  report "the migration ends" $?
  same "it stays off" "disabled inactive" "$(enabled) $(property ActiveState)"
  nothing_lost
}
case_stopped() { # old deb rpm
  use_the_agent
  systemctl stop netdata.service
  user_files > /tmp/user-files
  touch "${hold}"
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
  within 30 migrated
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
  touch "${hold}"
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
  touch "${hold}"
  get upgrade
  [ "${1:-}" = early ] || complete_migration enabled
  mkdir -p "${state}/store/releases/v3"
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
  check "the message about the releases" grep "rm -rf ${state}" /tmp/log.back
  check "they are still there" test -d "${state}/store"
  nothing_lost
  updates_are on
  with 0 systemctl restart netdata.service
  # And again.
  rm -f "${hold}"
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
  mkdir -p "${state}/store/releases/v3"
  withdraw_old
  get remove
  cp /tmp/log /tmp/log.remove
  same "it is gone" "" "$(version_of netdata)"
  check "nothing runs" fails pgrep 'nd-manager|netdata'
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

case_static() { # clean deb rpm
  mkdir -p /opt/netdata/bin
  printf '#!/bin/sh\nexec sleep 1000\n' > /opt/netdata/bin/netdata
  chmod +x /opt/netdata/bin/netdata
  printf '[Service]\nExecStart=/opt/netdata/bin/netdata\n[Install]\nWantedBy=multi-user.target\n' > /etc/systemd/system/netdata.service
  systemctl daemon-reload
  systemctl enable --now netdata.service 2> /dev/null
  local old
  old=$(pid)
  touch "${hold}"
  offer new
  get install
  same "the static Agent goes on" "${old} active" "$(pid) $(property ActiveState)"
  same "what the migration finds" "static /opt/netdata" "$(grep -v '^#' "${before}")"
  check "it was started" active netdata-migrate.service
  rm -f "${hold}"
}

case_distribution() { # distribution deb rpm
  within 60 test -s /var/lib/netdata/registry/netdata.public.unique.id
  report "the Agent of the distribution runs" $? "$(packages | tr '\n' ' ')"
  local id old
  id=$(cat /var/lib/netdata/registry/netdata.public.unique.id)
  old=$(pid)
  echo cache > /var/cache/netdata/marker
  touch "${hold}"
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
  mkdir -p /opt/t
  find /real -maxdepth 1 -type f ! -name manager -exec cp {} /opt/t/ \;
  use_the_agent
  id=$(cat /var/lib/netdata/registry/netdata.public.unique.id)
  offer new
  get upgrade
  within 180 migrated
  report "the migration ends" $? "$(journalctl -o cat -n 1 -u netdata-migrate.service)"
  within 60 agent_answers
  report "the Agent of the release answers" $? "$(netdata -V 2>&1)"
  same "it is from the store" 0 "$(pgrep -x netdata | while read -r p; do readlink "/proc/${p}/exe"; done | grep -vc "^${store}/releases/")"
  same "the identity" "${id}" "$(cat /var/lib/netdata/registry/netdata.public.unique.id)"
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
  check "nothing runs" fails pgrep 'nd-manager|netdata'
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
      stand_in
    fi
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
