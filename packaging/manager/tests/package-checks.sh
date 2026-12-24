#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# The cases of run-package.sh. 'run CASE' runs one in its container.

set -u

# They change the system that they run on.
[ -e /.dockerenv ] || { echo "$0 is only for the containers of run-package.sh and run-archive.sh" >&2; exit 2; }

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
# Ends the case, which then counts neither as passed nor as failed.
not_tested() { # WHY
  echo "not tested: $1"
  exit 76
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
  ! grep -q '^download:' /etc/netdata-manager/config.yaml || return 0
  printf "download:\n  sources:\n    - {repository: '%s/netdata/agent', plain_http: true}\n" "${registry}" >> /etc/netdata-manager/config.yaml
  # It sees that itself, but only after a minute with the real registry, which it cannot reach.
  [ -n "${patient:-}" ] || ! active netdata-migrate.service 2> /dev/null || systemctl restart netdata-migrate.service
}
# Without the registry of the tests.
all_running() {
  local pid
  for pid in $(pgrep 'nd-manager|netdata'); do
    tr '\0' ' ' 2> /dev/null < "/proc/${pid}/cmdline" | grep -v '^/nd-manager \(serve\|files\)'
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
  local wrong command
  same "the package has the new version" "$1" "$(version_of netdata)"
  # netdata-user can stay: it only has a file for systemd-sysusers, and the way back needs it.
  wrong=$(packages | grep -v " $1\$" | grep -v '^config-files\| netdata-user ' | tr '\n' ' ')
  [ ${format} = deb ] || wrong=$(packages | grep -v '^installed netdata [^ ]*$' | tr '\n' ' ')
  same "no old package is installed" "" "${wrong}"
  for command in nd-mcp topology-ip-intel-downloader; do
    same "${command} is that of the active release" "${state}/store/current/usr/sbin/${command}" "$(readlink "/usr/sbin/${command}")"
  done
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
  local pid file
  for pid in $(pgrep -x netdata); do
    file=$(readlink "/proc/${pid}/exe")
    # A child of such a script is another program a moment later.
    [ "$(cat "/proc/${pid}/comm" 2> /dev/null)" = netdata ] || continue
    echo "${file}" | grep -v "^${state}/store/\|/\(dash\|bash\|sh\)$"
  done
}
# As the packages of before. Only xenstat has no component, and that has to be told.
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
      cups | systemd-units) name=go ;;
    esac
    case "${installed}" in *" ${name} "*) continue ;; esac
    [ "${name}" = xenstat ] && grep -q "Goes away: '${name}'" /tmp/told || missing="${missing} ${name}"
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
  # For connect().
  # shellcheck disable=SC2034
  local patient=1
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
  # From another time, so it says nothing about this system.
  mkdir -p "${state}" "${guard%/*}"
  echo 'netdata 1.0' > "${before}"
  printf '[Unit]\nRefuseManualStart=yes\n' > "${guard}"
  offer new
  get install
  only_new_packages "${new}"
  check "the users exist" users_exist
  # nd-manager makes them for the user that its configuration names.
  same "the package makes no directory of the Agent" "" "$(ls -d /var/lib/netdata /var/cache/netdata 2> /dev/null)"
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

# A new system that downloads its first release, with directories as they are on Ubuntu with rsyslog, and on a host whose
# administrator has moved one to a larger disk.
new_system() {
  getent group syslog > /dev/null || groupadd --system syslog
  chgrp syslog /var/log
  chmod 0775 /var/log
  mkdir -p /data
  cp -a /var/cache /data/
  rm -rf /var/cache
  ln -s /data/cache /var/cache
}
first_release() { # CHANNEL
  mkdir -p /etc/netdata-manager
  echo "channel: $1" > /etc/netdata-manager/config.yaml
  connect
  systemctl restart netdata.service
  within 90 release_answers
  report "the first release answers" $? "$(nd-manager status 2>&1 | head -c 600 | tr '\n' ' ')"
  same "it can write everywhere" "netdata netdata netdata" \
    "$(stat -L -c %U /var/lib/netdata /var/cache/netdata /var/log/netdata 2>&1 | xargs)"
}
has_restarted() { [ "$(property NRestarts)" != 0 ]; }
case_fresh-release() { # clean deb rpm
  new_system
  offer new
  get install
  first_release stable
  # The sandbox of the service must let nd-manager do what it says.
  printf '[stream]\n' > /etc/netdata/stream.conf
  chmod 0600 /etc/netdata/stream.conf
  # As earlier Agents did at each start, for who restores a backup.
  mkdir -p /var/cache/netdata/dbengine
  touch /var/cache/netdata/dbengine/restored /var/lib/netdata/registry/restored
  systemctl restart netdata.service
  within 60 release_answers
  report "it starts with settings of root" $? "$(nd-manager status 2>&1 | head -c 600 | tr '\n' ' ')"
  same "which its user can read now" "root netdata 640" "$(stat -c '%U %G %a' /etc/netdata/stream.conf)"
  same "and with files of root" "netdata netdata" \
    "$(stat -c %U /var/cache/netdata/dbengine/restored /var/lib/netdata/registry/restored | xargs)"

  # A backup of another system, and a larger disk.
  printf '[directories]\n    cache = /data/cache\n' > /etc/netdata/netdata.conf
  mkdir -p /data/cache/dbengine
  touch /data/cache/dbengine/restored
  chown 4711:4711 /data/cache/dbengine /var/lib/netdata/registry/restored
  # Then the user of the Agent can change what is there, but not from inside of the service.
  chown netdata /etc/netdata/edit-config
  systemctl restart netdata.service
  within 60 release_answers
  report "it starts with the files of another system" $?
  same "which belong to its user now" "netdata netdata netdata netdata" \
    "$(stat -c %U /data/cache /data/cache/dbengine /data/cache/dbengine/restored /var/lib/netdata/registry/restored | xargs)"
  fails nsenter -t "$(cat /opt/t/agent/pid)" -m setpriv --reuid netdata --clear-groups --bounding-set=-all \
    sh -c 'echo changed >> /etc/netdata/edit-config' 2> /tmp/log
  report "the Agent changes no settings" $? "$(cat /tmp/log)"
  check "because of the sandbox" grep -i 'read-only' /tmp/log

  # A tool replaces the settings, and later the Agent has to start again.
  chown root:root /etc/netdata/stream.conf
  chmod 0600 /etc/netdata/stream.conf
  kill -9 "$(cat /opt/t/agent/pid)"
  within 90 has_restarted && within 60 release_answers
  report "the service starts again to read them" $? "$(nd-manager status 2>&1 | head -c 600 | tr '\n' ' ')"
  same "and can" "root netdata 640" "$(stat -c '%U %G %a' /etc/netdata/stream.conf)"
}
# With the release of a real Agent.
case_real-fresh() { # clean
  new_system
  mkdir -p /etc/netdata
  printf '[plugins]\n    ebpf = no\n    ebpf-go = no\n' > /etc/netdata/netdata.conf
  offer new
  get install
  case $(cat /opt/t/version) in *-nightly) first_release nightly ;; *) first_release stable ;; esac
  within 60 agent_answers
  report "the Agent answers" $? "$(netdata -V 2>&1)"
  touch /tmp/now
  within 90 has_new_metrics /var/cache/netdata/
  report "it writes metrics" $?
  same "nothing failed" "success 0" "$(property Result) $(property NRestarts)"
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
  same "its directory in /run" "netdata 755" "$(stat -c '%U %a' /run/netdata)"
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

  # A static installation has come back, and its init script replaced that of the package.
  get install
  get remove
  printf '#!/bin/sh\nexec /opt/netdata/bin/netdata\n' > /etc/init.d/netdata
  with 0 apt-get purge -y -q netdata
  check "that of a static installation stays" grep /opt/netdata/bin/netdata /etc/init.d/netdata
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
  same "its commands are no links any more" "" "$(readlink /usr/sbin/nd-mcp /usr/sbin/topology-ip-intel-downloader)"
  check "it is a program" test -x /usr/sbin/nd-mcp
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
  same "its commands too" "" "$(readlink /usr/sbin/nd-mcp /usr/sbin/topology-ip-intel-downloader)"
  same "nothing runs" "" "$(all_running)"
  check "the store is deleted" test ! -e "${state}"
  check "the user hears of it" grep "deleted the downloaded releases" /tmp/log.remove
  nothing_lost
  same "no job is left" "" "$(ls /etc/cron.daily /etc/cron.d | grep netdata)"
  same "no unit is left, and none is masked" "" "$(systemctl list-unit-files 'netdata*' --no-legend)"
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

static_id() { cat /opt/netdata/var/lib/netdata/registry/netdata.public.unique.id; }
static_unit() { grep -q 'ExecStart=.*/opt/netdata/' /usr/lib/systemd/system/netdata.service; }
# With STATIC the real one.
install_static() {
  mkdir -p /opt/netdata/etc/netdata
  if [ -e /static.run ]; then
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
    mkdir -p /opt/netdata/bin/srv /opt/netdata/usr/libexec/netdata/plugins.d /etc/cron.daily
    mkdir -p /opt/netdata/var/lib/netdata/registry /opt/netdata/var/cache/netdata /opt/netdata/var/log/netdata
    # A shell, because 'sleep' is a script in some distributions. It waits for ever, without a process of its own for that.
    cp "$(readlink -f "$(command -v bash)")" /opt/netdata/bin/srv/netdata
    mkfifo -m 0600 /opt/netdata/bin/never
    printf '#!/bin/sh\nexec /opt/netdata/bin/srv/netdata -c "read -r _ <> /opt/netdata/bin/never"\n' > /opt/netdata/bin/netdata
    printf '#!/bin/sh\necho "$*" >> /tmp/static-updater\n[ "$1" != --enable-auto-updates ] || ln -sf "$0" /etc/cron.daily/netdata-updater\n' \
      > /opt/netdata/usr/libexec/netdata/netdata-updater.sh
    cp "$(command -v sleep)" /opt/netdata/usr/libexec/netdata/plugins.d/apps.plugin
    chmod +x /opt/netdata/bin/netdata /opt/netdata/usr/libexec/netdata/netdata-updater.sh
    chmod 4755 /opt/netdata/usr/libexec/netdata/plugins.d/apps.plugin
    /opt/netdata/usr/libexec/netdata/netdata-updater.sh --enable-auto-updates
    echo 0-1-2-3 > /opt/netdata/var/lib/netdata/registry/netdata.public.unique.id
    echo metrics > /opt/netdata/var/cache/netdata/marker
    printf '[directories]\n    cache = /opt/netdata/var/cache/netdata\n' > /opt/netdata/etc/netdata/netdata.conf
    printf '[Service]\nExecStart=/opt/netdata/bin/netdata\nRestart=on-failure\n[Install]\nWantedBy=multi-user.target\n' > "$(static_units)/netdata.service"
    printf '/opt/netdata/var/log/netdata/*.log {\n  daily\n}\n' > /etc/logrotate.d/netdata
    systemctl daemon-reload
    systemctl enable --now netdata.service 2> /dev/null
  fi
}
# Where its installer puts them.
static_units() { if [ -d /usr/lib/systemd/system ]; then echo /usr/lib/systemd/system; else echo /lib/systemd/system; fi; }
# Where /lib is not /usr/lib, systemd looks there first. Both the package and the archive have it.
has_units_in_lib() { [ "$(readlink -f /lib/systemd/system)" != "$(readlink -f /usr/lib/systemd/system)" ]; }
move_static_units() {
  has_units_in_lib || not_tested "/lib is /usr/lib here"
  if [ -e /usr/lib/systemd/system/netdata.service ]; then
    mv /usr/lib/systemd/system/netdata.service /lib/systemd/system/
    systemctl daemon-reload
    systemctl reenable --quiet netdata.service
  fi
  printf '[Service]\nType=oneshot\nExecStart=/opt/netdata/usr/libexec/netdata/netdata-updater.sh\n' > /lib/systemd/system/netdata-updater.service
  systemctl daemon-reload
  same "the unit of the static installation" /lib/systemd/system/netdata.service "$(property FragmentPath)"
}
own_units() {
  same "the unit is that of nd-manager" /usr/lib/systemd/system/netdata.service "$(property FragmentPath)"
  same "and so is that of the daily job" /usr/lib/systemd/system/netdata-updater.service "$(property FragmentPath netdata-updater.service)"
}
static_runs() { active && pgrep -f '^/opt/netdata/bin/srv/netdata' > /dev/null && [ "$(program)" = netdata ]; }
# What the package leaves until the state is copied: the earlier Agent, with a unit that a restart of the system starts.
static_goes_on() { # EXPECTED_ENABLED
  within 20 static_runs
  report "the static Agent runs" $? "$(program)"
  same "with the unit of before" "$1 /etc/systemd/system/netdata.service" "$(enabled) $(property FragmentPath)"
  same "nothing is masked or guarded" "" "$(ls "${guard}" 2> /dev/null)"
}
moved() { # What came from there
  same "the identity" "$1" "$(cat /var/lib/netdata/registry/netdata.public.unique.id)"
  same "the metrics" metrics "$(cat /var/cache/netdata/marker)"
  check "the unit is that of the package" test ! -e /etc/systemd/system/netdata.service
  same "the unit that counts" /usr/lib/systemd/system/netdata.service "$(readlink -f "$(property FragmentPath)")"
  same "no program there has the rights of root" "" "$(find /opt/netdata -xdev -type f -perm /6000 ! -path '/opt/netdata/var/*')"
}

case_static() { # clean deb rpm
  local old id
  install_static
  mkdir -p /opt/netdata/etc/netdata/health.d
  echo 'alarm: mine' > /opt/netdata/etc/netdata/health.d/mine.conf
  echo '# token' > /opt/netdata/etc/netdata/claim.conf
  chmod 0640 /opt/netdata/etc/netdata/claim.conf
  id=$(static_id)
  ls -l /etc/cron.daily | grep netdata
  old=$(pid)
  offer new
  get install
  same "the static Agent goes on" "${old} active" "$(pid) $(property ActiveState)"
  same "what the migration finds" "static /opt/netdata" "$(grep -v '^#' "${before}")"
  static_goes_on enabled
  check "it was started" active netdata-migrate.service
  complete_migration enabled
  journalctl -o cat -u netdata-migrate.service | grep -v '^nd-manager: \|^no source'
  same "the identity" "${id}" "$(cat /var/lib/netdata/registry/netdata.public.unique.id)"
  same "the files of the user" "alarm: mine # token 640" \
    "$(cat /etc/netdata/health.d/mine.conf /etc/netdata/claim.conf | tr '\n' ' ')$(stat -c %a /etc/netdata/claim.conf)"
  check "the directory that has moved is a comment" grep -qx '#    cache = /opt/netdata/var/cache/netdata' /etc/netdata/netdata.conf
  same "the owners" "netdata 770 netdata 755 netdata 755 root 755" \
    "$(stat -c '%U %a' /var/lib/netdata /var/cache/netdata /var/log/netdata /etc/netdata | tr '\n' ' ' | sed 's/ $//')"
  same "no program there has the rights of root" "" "$(find /opt/netdata -xdev -type f -perm /6000 ! -path '/opt/netdata/var/*')"
  if command -v getcap > /dev/null; then same "or capabilities" "" "$(getcap -r /opt/netdata 2> /dev/null)"; fi
  check "the unit is that of the package" test ! -e /etc/systemd/system/netdata.service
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
# The migration cannot go on, for good. run-package.sh starts the system again when a case ends with 75.
case_static-fails() { # clean deb rpm
  if [ ! -e /var/tmp/restarted ]; then
    install_static
    mkdir -p /data/cache /var/cache
    echo earlier > /data/cache/file
    rm -rf /var/cache/netdata
    ln -s /data/cache /var/cache/netdata
    offer new
    get install
    connect
    within 40 inactive netdata-migrate.service
    report "the migration ends" $? "$(journalctl -o cat -n 1 -u netdata-migrate.service)"
    same "for good" "exit-code 3" "$(property Result netdata-migrate.service) $(property ExecMainStatus netdata-migrate.service)"
    check "status says why" grep 'has files of another installation' <(nd-manager status)
    static_goes_on enabled
    kill -9 "$(pid)"
    sleep 1
    static_goes_on enabled
    touch /var/tmp/restarted
    [ "${failed}" -ne 0 ] || exit 75
    return
  fi
  static_goes_on enabled
  # The administrator helps.
  rm /data/cache/file
  systemctl restart netdata-migrate.service
  complete_migration enabled
  moved 0-1-2-3
}

# The program of the new unit ends before it is ready. Because of Restart=, systemd never says that it has failed.
case_static-new-fails() { # clean deb rpm
  install_static
  offer new
  get install
  use_drop_in flaky 'ExecStartPre=/bin/sh -c "test -e /run/ok || systemctl show -p FragmentPath netdata.service | grep -q =/etc/"'
  connect
  within 90 tried_in_vain
  report "the new service does not start" $? "$(journalctl -o cat -n 1 -u netdata-migrate.service)"
  static_goes_on enabled
  sleep 35
  static_goes_on enabled
  # Before the next attempt, somebody switches it off.
  systemctl disable --now netdata.service 2> /dev/null
  touch /run/ok
  systemctl restart netdata-migrate.service
  within 120 migrated
  report "the migration ends" $? "$(journalctl -o cat -n 1 -u netdata-migrate.service)"
  same "what is off stays off" "disabled inactive" "$(enabled) $(property ActiveState)"
  moved 0-1-2-3
}
# The system ends in the middle of the first start of the new service, which does not work.
case_static-restart() { # clean deb rpm
  if [ ! -e /var/tmp/restarted ]; then
    install_static
    offer new
    get install
    use_drop_in flaky 'ExecStartPre=/bin/sh -c "! systemctl show -p FragmentPath netdata.service | grep -q =/etc/ || exit 0; test -e /var/tmp/restarted || sleep 60; test -e /var/tmp/works"'
    connect
    within 90 grep -q '^copied' "${before}"
    report "the state is copied" $?
    within 20 test ! -e /etc/systemd/system/netdata.service
    report "the unit is that of the package" $?
    touch /var/tmp/restarted
    [ "${failed}" -ne 0 ] || exit 75
    return
  fi
  connect
  within 90 static_runs
  static_goes_on enabled
  same "with its own state" "0-1-2-3" "$(static_id)"
  touch /var/tmp/works
  systemctl restart netdata-migrate.service
  complete_migration enabled
  moved 0-1-2-3
  check "nothing is left" test ! -e "${state}/unused-copy"
}
# A backup with 'cp -al' gives each file a second name.
case_static-names() { # clean deb rpm
  local old stream=/opt/netdata/etc/netdata/stream.conf identity=/opt/netdata/var/lib/netdata/registry/netdata.public.unique.id
  install_static
  getent group netdata > /dev/null || groupadd --system netdata
  printf '[stream]\n    api key = x\n' > ${stream}
  chown root:netdata ${stream}
  chmod 0640 ${stream}
  cp -al /opt/netdata/etc /opt/backup
  ln ${identity} /opt/identity
  old=$(pid)
  offer new
  get install
  connect
  within 60 inactive netdata-migrate.service
  same "an identity of root with two names is refused" 3 "$(property ExecMainStatus netdata-migrate.service)"
  check "status says what to do" grep "cp -p '${identity}'" <(nd-manager status)
  same "before anything stops" "${old}" "$(pid)"
  static_goes_on enabled

  rm /opt/identity
  chown netdata /opt/netdata/etc/netdata
  systemctl restart netdata-migrate.service
  within 60 inactive netdata-migrate.service
  check "and so are settings, where others can have put them" grep "cp -p '${stream}'" <(nd-manager status)
  same "again before anything stops" "${old}" "$(pid)"

  chown root /opt/netdata/etc/netdata
  systemctl restart netdata-migrate.service
  complete_migration enabled
  moved 0-1-2-3
  check "the settings are there" cmp ${stream} /etc/netdata/stream.conf
}
# An administrator has made one directory of both.
case_static-same() { # clean deb rpm
  install_static
  ln -s /opt/netdata/var/cache/netdata /var/cache/netdata
  offer new
  get install
  complete_migration enabled
  same "the metrics" metrics "$(cat /var/cache/netdata/marker)"
  journalctl -o cat -u netdata-migrate.service > /tmp/log
  check "the log says what is still in use" grep '^.*/var/cache/netdata is a link into /opt/netdata' /tmp/log
  check "and does not say to delete it" fails grep 'rm -rf /opt/netdata' /tmp/log
}
case_static-lib() { # clean deb
  install_static
  move_static_units
  offer new
  get install
  complete_migration enabled
  own_units
}
tried_in_vain() { journalctl -o cat -u netdata-migrate.service | grep -q 'the new service does not start'; }

# Back to the static installation, as nd-manager says, and there again.
# The unit names the file, which only root can read. Earlier Agents read it as root.
private_settings() { # PROGRAM FILE
  printf '[global]\n    hostname = private\n' > "$2"
  chown root:root "$2"
  chmod 0600 "$2"
  use_drop_in mine "ExecStart=\nExecStart=$1 -P /run/netdata/netdata.pid -D -c $2"
  systemctl restart netdata.service
}
case_own-settings() { # old deb rpm
  local file=/etc/netdata/site.conf
  use_the_agent
  private_settings /usr/sbin/netdata "${file}"
  within 60 agent_answers
  report "2.13.1 runs with it" $?
  offer new
  get upgrade
  complete_migration enabled
  same "the group of the Agent can read it" "root:netdata 640" "$(stat -c '%U:%G %a' "${file}")"
  chown root:root "${file}"
  chmod 0600 "${file}"
  systemctl restart netdata.service
  within 30 release_answers
  report "each start allows it again" $?
}
case_static-own-settings() { # clean deb rpm
  install_static
  private_settings /opt/netdata/bin/netdata /opt/netdata/etc/netdata/site.conf
  within 10 static_runs
  report "the static Agent runs with it" $?
  offer new
  get install
  complete_migration enabled
  same "the group of the Agent can read it" "root:netdata 640" "$(stat -c '%U:%G %a' /etc/netdata/site.conf)"
  check "the new Agent gets the copy" grep -a -- '-c./etc/netdata/site.conf' "/proc/$(pid)/cmdline"
}
case_log-directory() { # old deb rpm
  use_the_agent
  systemctl stop netdata.service
  printf '[directories]\n    log = /var/log\n' >> /etc/netdata/netdata.conf
  mkdir -p /var/log/audit
  echo secret > /var/log/audit/audit.log
  chmod 0600 /var/log/audit/audit.log
  systemctl start netdata.service
  offer new
  get upgrade
  complete_migration enabled
  same "the files of others stay theirs" "root root" "$(stat -c %U /var/log/audit /var/log/audit/audit.log | xargs)"
}
case_static-back() { # clean deb rpm
  install_static
  cp /usr/lib/systemd/system/netdata.service /tmp/static.service
  cp /etc/logrotate.d/netdata /tmp/static.rotation
  offer new
  get install
  complete_migration enabled
  get remove
  # As its installer does.
  cp /tmp/static.service /usr/lib/systemd/system/netdata.service
  systemctl daemon-reload
  systemctl enable --now netdata.service 2> /dev/null
  within 20 static_runs
  report "the static Agent runs" $? "$(program)"
  same "and starts with the system" "enabled /usr/lib/systemd/system/netdata.service" \
    "$(enabled) $(readlink -f "$(property FragmentPath)")"
  echo later > /opt/netdata/var/cache/netdata/marker
  get install
  complete_migration enabled
  same "the state is the last one" "0-1-2-3 later" \
    "$(cat /var/lib/netdata/registry/netdata.public.unique.id /var/cache/netdata/marker | xargs)"
  [ ${format} = deb ] || return 0

  # Who has returned cleans up at some time.
  mkdir -p /opt/netdata/usr/lib/netdata/system/logrotate
  cp /tmp/static.rotation /opt/netdata/usr/lib/netdata/system/logrotate/netdata
  get remove
  cp /tmp/static.service /usr/lib/systemd/system/netdata.service
  systemctl daemon-reload
  systemctl enable --now netdata.service 2> /dev/null
  with 0 dpkg --purge netdata
  systemctl daemon-reload
  within 20 static_runs
  report "a purge leaves the static Agent alone" $?
  same "with its start" enabled "$(enabled)"
  check "and the rotation of its logs" grep /opt/netdata/ /etc/logrotate.d/netdata
  same "no records are left" "" "$(find /var/lib/systemd/deb-systemd-helper-* -name 'netdata*' 2> /dev/null)"
}

# In the middle, the package goes, or gets an update, or the updater of the static installation comes.
case_static-changes() { # clean deb rpm
  install_static
  local old unit=/usr/lib/systemd/system/netdata.service
  cp "${unit}" /tmp/static.service
  old=$(pid)
  offer new
  get install
  offer newer
  get upgrade
  same "an update of the package leaves the Agent alone" "${old}" "$(pid)"
  static_goes_on enabled

  # As after a failure in the middle of the copy, with an identity that is not the last one.
  systemctl stop netdata-migrate.service
  mkdir -p /var/lib/netdata/registry
  echo half > /var/lib/netdata/registry/netdata.public.unique.id
  sed -i 's/^static /copying /' "${before}"
  get remove
  same "after the removal, the Agent is the same" "${old}" "$(pid)"
  static_goes_on enabled
  same "its job for updates is back" /opt/netdata/usr/libexec/netdata/netdata-updater.sh "$(readlink -f /etc/cron.daily/netdata-updater)"
  if [ ${format} = deb ]; then
    with 0 apt-get purge -y -q netdata
    static_goes_on enabled
  fi
  systemctl restart netdata.service
  static_goes_on enabled

  get install
  same "it is a static installation again" "static /opt/netdata" "$(grep -v '^#' "${before}")"
  static_goes_on enabled
  # The updater of before installs its own unit again, and restarts the service.
  cp /tmp/static.service "${unit}"
  systemctl daemon-reload
  systemctl restart netdata.service
  static_goes_on enabled
  connect
  within 120 migrated
  report "the migration ends" $?
  within 30 release_answers
  report "the new Agent answers" $? "$(program)"
  journalctl -o cat -u netdata-migrate.service | grep 'Look at\|Wrote'
  same "the state is the last one" "0-1-2-3 metrics" "$(cat /var/lib/netdata/registry/netdata.public.unique.id /var/cache/netdata/marker | tr '\n' ' ' | sed 's/ $//')"

  # It is not in use any more, whatever the package does.
  echo newer > /var/cache/netdata/marker
  get remove
  same "after the removal nothing runs" "" "$(all_running)"
  same "no unit is left, and none is masked" "" "$(systemctl list-unit-files 'netdata*' --no-legend)"
  get install
  check "no migration is pending" migrated
  same "the state" newer "$(cat /var/cache/netdata/marker)"
}

case_static-off() { # clean deb rpm
  install_static
  systemctl disable --now netdata.service 2> /dev/null
  offer new
  get install
  same "it stays off" "disabled inactive" "$(enabled) $(property ActiveState)"
  connect
  within 150 migrated
  report "the migration ends" $?
  same "it is still off" "disabled inactive" "$(enabled) $(property ActiveState)"
  moved 0-1-2-3
}
case_static-masked() { # clean deb rpm
  install_static
  systemctl mask --now netdata.service 2> /dev/null
  offer new
  allowed_output='is masked\|preset failed' get install
  same "it stays masked" "masked inactive" "$(enabled) $(property ActiveState)"
  connect
  within 150 migrated
  report "the migration ends" $?
  same "it is still masked" "masked inactive" "$(enabled) $(property ActiveState)"
  same "the identity" 0-1-2-3 "$(cat /var/lib/netdata/registry/netdata.public.unique.id)"
}
# A unit of the administrator starts the static Agent, and does not say so.
case_static-own-unit() { # clean deb rpm
  install_static
  printf '#!/bin/sh\nexec /opt/netdata/bin/netdata\n' > /usr/local/bin/start-it
  chmod +x /usr/local/bin/start-it
  { echo '# mine' && sed 's|^ExecStart=.*|ExecStart=/usr/local/bin/start-it|' /usr/lib/systemd/system/netdata.service; } > /etc/systemd/system/netdata.service
  use_drop_in mine 'LimitNOFILE=4243'
  systemctl reenable netdata.service 2> /dev/null
  systemctl restart netdata.service
  offer new
  get install
  static_goes_on enabled
  connect
  within 120 migrated
  report "the migration ends" $?
  within 30 release_answers
  report "the new Agent answers" $? "$(program)"
  same "the unit is still that of the administrator" "# mine" "$(head -1 /etc/systemd/system/netdata.service)"
  same "so are the settings" 4243 "$(property LimitNOFILE)"
  same "the identity" 0-1-2-3 "$(cat /var/lib/netdata/registry/netdata.public.unique.id)"
}
# The directories of the package have files of an installation that is gone, perhaps for years.
case_static-stale() { # clean deb rpm
  install_static
  mkdir -p /var/lib/netdata/registry /var/cache/netdata
  echo OLD-ID > /var/lib/netdata/registry/netdata.public.unique.id
  echo old > /var/cache/netdata/marker
  offer new
  get install
  same "what the migration finds" "static /opt/netdata" "$(grep -v '^#' "${before}")"
  complete_migration enabled
  moved 0-1-2-3
  check "the journal names it" grep 'Taking over the static installation in /opt/netdata' <(journalctl -o cat -u netdata-migrate.service)
  same "the other is still there" OLD-ID "$(cat /var/lib/netdata.before-migration/registry/netdata.public.unique.id)"
}
# The Agent of the packages runs with its state in another place, and the static installation is not in use.
case_beside-static() { # old deb rpm
  within 60 agent_answers
  systemctl stop netdata.service
  mkdir -p /data
  mv /var/lib/netdata /data/netdata
  # The packages have these.
  mkdir -p /var/lib/netdata/registry /var/lib/netdata/cloud.d
  mkdir -p /opt/netdata/bin/srv /opt/netdata/etc/netdata /opt/netdata/var/lib/netdata/registry
  chown -R netdata:netdata /var/lib/netdata
  printf '[directories]\n  lib = /data/netdata\n  registry = /data/netdata/registry\n' >> /etc/netdata/netdata.conf
  echo '# ours' > /etc/netdata/claim.conf
  printf '#!/bin/sh\n' > /opt/netdata/bin/netdata
  chmod +x /opt/netdata/bin/netdata
  echo STATIC-ID > /opt/netdata/var/lib/netdata/registry/netdata.public.unique.id
  echo '# static' > /opt/netdata/etc/netdata/claim.conf
  systemctl start netdata.service
  within 60 agent_answers
  report "the Agent of the packages runs" $?
  offer new
  get upgrade
  check "the list has both" grep -qx 'beside /opt/netdata' "${before}"
  check "status names the other" grep 'a static installation in /opt/netdata' <(nd-manager status)
  complete_migration enabled
  same "the configuration is that of before" "# ours" "$(cat /etc/netdata/claim.conf)"
  same "nothing was put aside" "" "$(find /etc /var/lib /var/cache -maxdepth 2 -name '*.before-migration*')"
  check "no identity came from there" fails grep -rqs STATIC-ID /var/lib/netdata /data
  check "the journal names it" grep 'Nothing is taken over from a static installation' <(journalctl -o cat -u netdata-migrate.service)
}

# The packages are there too, but somebody has installed the static Agent over them.
case_static-over-packages() { # old deb rpm
  local dir
  within 60 agent_answers
  systemctl stop netdata.service
  install_static
  offer new
  get upgrade
  check "the list has the static one" grep -qx 'static /opt/netdata' "${before}"
  check "and the packages" grep -q '^netdata 2' "${before}"
  static_goes_on enabled
  connect
  within 60 inactive netdata-migrate.service
  report "the first attempt ends" $?
  # An overlay does not rename directories of the image.
  if [ -e "${before}" ]; then
    check "status says why" grep 'cannot be renamed' <(nd-manager status)
    static_goes_on enabled
    for dir in /var/lib/netdata /var/cache/netdata /var/log/netdata; do
      cp -a "${dir}" "${dir}.new"
      rm -rf "${dir}"
      mv "${dir}.new" "${dir}"
    done
    systemctl restart netdata-migrate.service
  fi
  complete_migration enabled
  moved 0-1-2-3
  same "what the other Agent had is still there" 1 "$(find /var/lib -maxdepth 1 -name 'netdata.before-migration*' | wc -l)"
}

# An init script starts it, and then nd-manager does.
case_static-init() { # nothing deb
  another_init
  mkdir -p /run/netdata
  systemctl() { :; }
  install_static
  unset -f systemctl
  # It was taken over once, and somebody uses it again. So only the init script and the pid file tell.
  touch /opt/netdata/.moved-to-nd-manager
  rm /usr/lib/systemd/system/netdata.service
  cat > /etc/init.d/netdata << 'END'
#!/bin/sh
### BEGIN INIT INFO
# Provides: netdata
# Required-Start: $remote_fs
# Required-Stop: $remote_fs
# Default-Start: 2 3 4 5
# Default-Stop: 0 1 6
# Short-Description: x
### END INIT INFO
pidfile=/opt/netdata/var/run/netdata/netdata.pid
case "$1" in
  start) mkdir -p "${pidfile%/*}"; start-stop-daemon -S -q -b -m -p "${pidfile}" -a /opt/netdata/bin/netdata ;;
  stop) start-stop-daemon -K -q -p "${pidfile}" ;;
esac
END
  chmod +x /etc/init.d/netdata
  /etc/init.d/netdata start
  within 10 pgrep -f '^/opt/netdata/bin/srv/netdata' > /dev/null
  report "the static Agent runs" $?
  offer new
  get install
  same "what the migration finds" "static /opt/netdata" "$(grep -v '^#' "${before}")"
  within 20 pgrep -f '^/opt/netdata/bin/srv/netdata' > /dev/null
  report "nd-manager starts it" $? "$(pgrep -a nd-manager)"
  same "there is one" 1 "$(pgrep -c -f '^/opt/netdata/bin/srv/netdata')"
  connect
  within 150 test ! -e "${before}"
  report "nd-manager completes the migration" $? "$(tail -1 /var/log/netdata-manager.log)"
  within 30 release_answers
  report "the new Agent answers" $?
  same "no old Agent is left" "" "$(pgrep -f '^/opt/netdata/bin/srv/netdata')"
  same "the state" "0-1-2-3 metrics" "$(cat /var/lib/netdata/registry/netdata.public.unique.id /var/cache/netdata/marker | tr '\n' ' ' | sed 's/ $//')"
}

# From the source, with the prefix '/'. No package has these files.
case_source() { # clean deb
  printf '/var/log/netdata/*.log {\n  weekly\n}\n' > /etc/logrotate.d/netdata
  cp "$(command -v sleep)" /usr/sbin/netdata
  printf '[Service]\nExecStart=/usr/sbin/netdata 100000\n[Install]\nWantedBy=multi-user.target\n' > /usr/lib/systemd/system/netdata.service
  systemctl daemon-reload
  systemctl enable --now netdata.service 2> /dev/null
  offer new
  get install
  only_new_packages "${new}"
  check "the file of before is kept" grep weekly /etc/logrotate.d/netdata.dpkg-old
  complete_migration enabled
}

# No release can run there.
case_noexec() { # clean deb rpm
  install_static
  mkdir -p "${state}"
  mount -t tmpfs -o noexec tmpfs "${state}"
  offer new
  get install
  connect
  within 40 inactive netdata-migrate.service
  report "the migration ends" $? "$(journalctl -o cat -n 1 -u netdata-migrate.service)"
  same "for good" "exit-code 3" "$(property Result netdata-migrate.service) $(property ExecMainStatus netdata-migrate.service)"
  check "status says why" grep noexec <(nd-manager status)
  check "nothing was downloaded" test ! -d "${state}/store/releases"
  static_goes_on enabled
  mount -o remount,exec "${state}"
  systemctl restart netdata-migrate.service
  complete_migration enabled
  moved 0-1-2-3
}

# Something that the unit needs is not there yet.
case_start-fails() { # old deb rpm
  use_the_agent
  printf '[Service]\nType=oneshot\nExecStart=/usr/bin/test -e /run/ok\n' > /etc/systemd/system/flaky.service
  printf '[Unit]\nRequires=flaky.service\nAfter=flaky.service\n' > /etc/systemd/system/netdata.service.d/flaky.conf
  offer new
  get upgrade
  connect
  within 60 failed_once
  report "it does not start" $? "$(journalctl -o cat -n 1 -u netdata-migrate.service)"
  touch /run/ok
  complete_migration enabled
  nothing_lost
}
failed_once() { journalctl -o cat -u netdata-migrate.service | grep -q 'the service does not start'; }

# The command that 'status' prints, when the new Agent does not work.
case_back-printed() { # old deb rpm
  use_the_agent
  echo dies > /opt/t/behaviour
  offer new
  get upgrade
  connect
  local command
  within 150 way_back > /dev/null
  report "status has a way back" $? "$(way_back)"
  command=$(way_back)
  # As who reads it would, but without a question.
  command=$(echo "${command}" | sed 's/^\(apt-get\|dnf\|yum\) /\1 -y /; s/^zypper /zypper -n /')
  with 0 sh -c "${command}"
  same "the old version is back" 2.13.1 "$(version_of netdata | sed 's/+.*//')"
  same "in all packages" "" "$(packages | grep '^installed' | grep -v ' 2\.13\.1' | tr '\n' ' ')"
  within 60 agent_answers
  report "the old Agent runs" $? "$(program)"
  nothing_lost
}
way_back() { nd-manager status | sed -n 's/^ *The way back:* *//p' | grep .; }

# The settings of an administrator, and what they do to a real Agent. Not in 'list': see REAL in run-package.sh.
case_real-settings() { # old
  within 60 agent_answers
  systemctl stop netdata.service
  useradd --system --no-create-home monitor
  mkdir -p /srv/netdata-cache /etc/netdata/custom-plugins.d
  own_plugin custom /etc/netdata/custom-plugins.d
  own_plugin lost /usr/libexec/netdata/plugins.d
  {
    echo '[global]'
    echo '  run as user = monitor'
    echo '[directories]'
    echo '  cache = /srv/netdata-cache'
    echo '  plugins = "/usr/libexec/netdata/plugins.d" "/etc/netdata/custom-plugins.d"'
    echo '  stock config = /usr/lib/netdata/conf.d'
  } >> /etc/netdata/netdata.conf
  chown monitor /srv/netdata-cache
  settings_of_root /etc/netdata
  use_drop_in mine 'LimitNOFILE=4243\nEnvironment=MINE=1\nCapabilityBoundingSet=CAP_DAC_READ_SEARCH CAP_SYS_PTRACE CAP_SETUID CAP_SETGID CAP_CHOWN CAP_FOWNER CAP_KILL'
  systemctl start netdata.service
  within 60 agent_answers
  report "the old Agent runs as monitor" $? "$(ps -o user= -p "$(pid)")"
  within 60 has_chart mine.custom
  report "with a plugin of the administrator" $?
  sleep 20
  of_others monitor /srv/netdata-cache > /tmp/of-others
  echo "of other users before: $(tr '\n' ' ' < /tmp/of-others)"
  offer new
  get upgrade
  complete_migration enabled
  configuration_is 'user: "monitor"'
  real_agent_is_right monitor /srv/netdata-cache
  within 90 has_chart mine.custom
  report "the plugin of the administrator runs" $?
  check "the lost one is named" grep 'Look at /usr/libexec/netdata/plugins.d/minelost.plugin' <(journalctl -o cat -u netdata-migrate.service)
  same "the settings of the administrator count" "4243 MINE=1" "$(property LimitNOFILE) $(property Environment | tr ' ' '\n' | grep MINE)"
  settings_are_read monitor
}
# The earlier Agent read them before it became another user.
settings_of_root() { # DIRECTORY
  printf '[stream]\n    enabled = yes\n    destination = 127.0.0.1:1\n    api key = 11111111-2222-3333-4444-555555555555\n' > "$1/stream.conf"
  chown root:root "$1/netdata.conf" "$1/stream.conf"
  chmod 0600 "$1/netdata.conf" "$1/stream.conf"
}
settings_are_read() { # USER
  same "the user of the Agent can read its settings" "root $(id -gn "$1") 640 root $(id -gn "$1") 640" \
    "$(stat -c '%U %G %a' /etc/netdata/netdata.conf /etc/netdata/stream.conf | xargs)"
  check "the journal tells it" grep 'could not read' <(journalctl -o cat -u netdata-migrate.service)
  within 60 streams
  report "the Agent streams where it should" $?
}
streams() { journalctl --namespace=netdata -o cat -u netdata.service --since=-5min | grep -q '127.0.0.1:1'; }
own_plugin() { # NAME DIRECTORY
  printf '#!/bin/sh\necho "CHART mine.%s \x27\x27 t u f mine.%s line 1 1"; echo "DIMENSION a"\nwhile :; do echo "BEGIN mine.%s"; echo "SET a = 1"; echo END; sleep 1; done\n' \
    "$1" "$1" "$1" > "$2/mine$1.plugin"
  chmod 0755 "$2/mine$1.plugin"
}
has_chart() { curl -s --max-time 5 http://localhost:19999/api/v1/charts | grep -q "\"$1\""; }
agent_id() { curl -s --max-time 5 http://localhost:19999/api/v1/info | sed -n 's/.*"uid": *"\([^"]*\)".*/\1/p' | head -1; }
# Now, after what each start of the system does, and after a restart.
real_agent_is_right() { # USER CACHE
  local id path when
  id=$(cat /var/lib/netdata/registry/netdata.public.unique.id)
  history_is_there
  for when in now "after a restart"; do
    within 60 agent_answers
    report "${when}: the Agent answers" $? "$(netdata -V 2>&1)"
    same "${when}: its user" "$1" "$(ps -o user:32= -p "$(pgrep -x netdata | head -1)" | tr -d ' ')"
    same "${when}: its identity" "${id}" "$(agent_id)"
    for path in /var/lib/netdata /var/lib/netdata/registry /var/lib/netdata/cloud.d /var/log/netdata "$2"; do
      same "${when}: the owner of ${path}" "$1" "$(stat -c %U "${path}")"
    done
    touch /tmp/now
    within 90 has_new_metrics "$2"
    report "${when}: it writes metrics" $? "$(find "$2" -newer /tmp/now -name '*.db*' | head -3 | tr '\n' ' ')"
    # The earlier Agent did not change the owner of all that is in there.
    same "${when}: nothing more belongs to another user" "" "$(of_others "$1" "$2" | grep -vxFf /tmp/of-others | head -5 | tr '\n' ' ')"
    same "${when}: nothing failed" "success 0" "$(property Result) $(property NRestarts)"
    [ "${when}" = now ] || break
    systemd-tmpfiles --create
    systemctl restart netdata.service
  done
  history_is_there
}
of_others() { (cd /var/lib/netdata && find . ! -user "$1" ! -user root); (cd "$2" && find "$2" ! -user "$1" ! -user root); }
has_new_metrics() { [ -n "$(find "$1" -newer /tmp/now -name '*.db*' | head -1)" ]; }

# An administrator restores a backup as root, with plain cp: first the identity, then the metrics.
case_real-restore() { # old
  use_the_agent
  offer new
  get upgrade
  complete_migration enabled
  within 60 agent_answers
  local file=/var/lib/netdata/registry/netdata.public.unique.id restored=11111111-2222-3333-4444-555555555555
  systemctl stop netdata.service
  cp "${file}" /root/id
  printf %s "${restored}" > /root/id
  rm "${file}"
  cp /root/id "${file}"
  systemctl start netdata.service
  within 60 agent_answers
  report "the Agent answers" $?
  same "it has the restored identity" "${restored} ${restored}" "$(agent_id) $(cat "${file}")"
  sleep 20
  systemctl stop netdata.service
  cp -R /var/cache/netdata /root/cache
  rm -rf /var/cache/netdata/dbengine*
  cp -R /root/cache/dbengine* /var/cache/netdata/
  touch /tmp/now
  systemctl start netdata.service
  within 100 agent_answers
  report "the Agent answers with restored metrics" $? "$(property ActiveState) $(property NRestarts)"
  within 90 has_new_metrics /var/cache/netdata
  report "it writes new ones" $?
}

# The settings of 'real-settings' in a static installation, which needs STATIC too.
case_real-static-user() { # clean
  useradd --system --no-create-home monitor
  mkdir -p /opt/netdata/etc/netdata
  install_static
  systemctl stop netdata.service
  printf '[global]\n    run as user = monitor\n' >> /opt/netdata/etc/netdata/netdata.conf
  settings_of_root /opt/netdata/etc/netdata
  systemctl start netdata.service
  within 60 agent_answers
  report "the static Agent runs as monitor" $? "$(ps -o user= -p "$(pgrep -f '^/opt/netdata/bin/srv/netdata' | head -1)")"
  sleep 20
  (cd /opt/netdata/var/lib/netdata && find . ! -user monitor ! -user root) > /tmp/of-others
  offer new
  get install
  complete_migration enabled
  configuration_is 'user: "monitor"'
  real_agent_is_right monitor /var/cache/netdata
  settings_are_read monitor
}

# The user of the Agent is not in /etc/passwd. systemd-userdb stands for LDAP and the like.
case_real-directory-user() { # old
  local uid gid
  [ -x /usr/lib/systemd/systemd-userdbd ] || not_tested "this systemd has no systemd-userdbd"
  systemctl stop netdata.service
  uid=$(id -u netdata)
  gid=$(id -g netdata)
  sed -i 's/^passwd:.*/passwd: files systemd/; s/^group:.*/group: files systemd/' /etc/nsswitch.conf
  # dpkg-statoverride of the old packages would stop dpkg.
  [ ${format} = rpm ] || dpkg-statoverride --list | awk '{ print $4 }' | xargs -r -n 1 dpkg-statoverride --remove
  sed -i '/^netdata:/d' /etc/passwd /etc/group /etc/shadow /etc/gshadow
  mkdir -p /etc/userdb
  printf '{"userName":"netdata","uid":%s,"gid":%s,"disposition":"regular","homeDirectory":"/var/lib/netdata","shell":"/usr/sbin/nologin"}' "${uid}" "${gid}" > /etc/userdb/netdata.user
  ln -s netdata.user "/etc/userdb/${uid}.user"
  printf '{"groupName":"netdata","gid":%s,"disposition":"regular"}' "${gid}" > /etc/userdb/netdata.group
  ln -s netdata.group "/etc/userdb/${gid}.group"
  systemctl restart systemd-userdbd.socket systemd-userdbd.service 2> /dev/null
  same "getent finds the user" "netdata:${uid}" "$(getent passwd netdata | sed 's/:[^:]*:\([0-9]*\):.*/:\1/')"
  systemctl start netdata.service
  within 60 agent_answers
  report "the old Agent runs" $?
  sleep 20
  : > /tmp/of-others
  offer new
  allowed_output='sysusers\|tmpfiles' get upgrade
  same "nobody made another one" 0 "$(grep -c '^netdata:' /etc/passwd)"
  complete_migration enabled
  real_agent_is_right netdata /var/cache/netdata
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

# ---------------------------------------------------------------------------------------------------------------------
# kickstart.sh, as people install it. The Agent answers when it ends.

kickstart() { # OPTION...
  [ -e /tmp/kickstart.sh ] || {
    # Not ten minutes for each case that fails. The package repositories are here too.
    # apt tells about the names of lists that it tries.
    allowed_output='^W: Symlinking file'
    sed "s/^ND_MANAGER_WAIT=.*/ND_MANAGER_WAIT=${patience:-60}/; s/^ND_MANAGER_DOWNLOAD_WAIT=.*/ND_MANAGER_DOWNLOAD_WAIT=${patience:-90}/
      s,https://repository.netdata.cloud,http://127.0.0.1:8099/repository.netdata.cloud," /kickstart.sh > /tmp/kickstart.sh
  }
  sh /tmp/kickstart.sh --non-interactive --disable-telemetry "$@"
}
claimed_with() { # TOKEN
  same "the claiming configuration" "[global] url = https://app.netdata.cloud token = $1 rooms = a-room" "$(xargs < /etc/netdata/claim.conf)"
  same "who can read it" "640 root:netdata" "$(stat -c '%a %U:%G' /etc/netdata/claim.conf)"
}
answers_now() {
  release_answers
  report "the Agent answers when kickstart ends" $? "$(nd-manager status 2>&1 | head -5 | tr '\n' ' ')"
}
serve_files() { # DIRECTORY
  pgrep -f '^/nd-manager files' > /dev/null || {
    setsid /nd-manager files 127.0.0.1:8099 "$1" < /dev/null > /dev/null 2>&1 &
  }
}
# What kickstart finds: a package with the settings for the package manager, and the one of nd-manager.
publish_packages() { # new | newer
  [ -e /nd-manager ] || not_tested "it needs releases"
  local id version prefix build=/tmp/repo-package site=/srv/site/repository.netdata.cloud/repos
  id=$(. /etc/os-release && echo "${ID}")
  version=$(. /etc/os-release && echo "${VERSION_ID}")
  mkdir -p "${build}"
  case ${manager} in
    apt)
      prefix=${id}/$(. /etc/os-release && echo "${VERSION_CODENAME}")
      mkdir -p "${build}/DEBIAN" "${build}/etc/apt/sources.list.d" "${site}/repoconfig/${prefix}" "${site}/stable/${prefix}"
      printf 'Package: netdata-repo\nVersion: 5-6\nArchitecture: all\nMaintainer: test\nDescription: test\n' > "${build}/DEBIAN/control"
      echo "deb [trusted=yes] file:${site}/stable/${prefix} ./" > "${build}/etc/apt/sources.list.d/netdata.list"
      dpkg-deb --root-owner-group -b "${build}" "${site}/repoconfig/${prefix}/netdata-repo_5-6+${id}${version}_all.deb" > /dev/null
      cp /packages/"$1"/* "${site}/stable/${prefix}/"
      (cd "${site}/stable/${prefix}" && apt-ftparchive packages . > Packages && apt-ftparchive release . > InRelease && touch .currently.published)
      ;;
    dnf)
      command -v rpmbuild > /dev/null || not_tested "there is no rpmbuild"
      case ${id} in fedora) prefix=fedora/${version} ;; *) prefix=el/${version%%.*} ;; esac
      prefix=${prefix}/$(uname -m)
      mkdir -p "${site}/repoconfig/${prefix}" "${site}/stable/${prefix}" /repo/epel
      cp /packages/"$1"/* "${site}/stable/${prefix}/"
      createrepo_c -q "${site}/stable/${prefix}"
      touch "${site}/stable/${prefix}/.currently.published"
      printf '[netdata]\nname=netdata\nbaseurl=file://%s\ngpgcheck=0\nenabled=1\n' "${site}/stable/${prefix}" > "${build}/netdata.repo"
      printf 'Name: netdata-repo\nVersion: 5\nRelease: 6\nSummary: test\nLicense: test\nBuildArch: noarch\n%%description\ntest\n%%install\ninstall -D -m 0644 %s %%{buildroot}/etc/yum.repos.d/netdata.repo\n%%files\n/etc/yum.repos.d/netdata.repo\n' \
        "${build}/netdata.repo" > "${build}/netdata-repo.spec"
      # On EL kickstart wants it, for the libraries that earlier versions need.
      printf 'Name: epel-release\nVersion: 1\nRelease: 1\nSummary: test\nLicense: test\nBuildArch: noarch\n%%description\ntest\n%%files\n' > "${build}/epel-release.spec"
      rpmbuild -bb --quiet --define "_rpmdir ${build}" "${build}"/*.spec > /tmp/out 2>&1 || report "the packages for the repositories" 1 "$(tail -3 /tmp/out)"
      cp "${build}/noarch/netdata-repo-5-6.noarch.rpm" "${site}/repoconfig/${prefix}/"
      cp "${build}/noarch/epel-release-1-1.noarch.rpm" /repo/epel/
      createrepo_c -q /repo/epel
      printf '[epel-here]\nname=epel-here\nbaseurl=file:///repo/epel\ngpgcheck=0\nenabled=1\n' > /etc/yum.repos.d/epel-here.repo
      ;;
    *) not_tested "not made for ${manager}" ;;
  esac
  serve_files /srv/site
}
# The registry of the tests, as soon as somebody has written the settings.
connect_later() {
  until [ -s /etc/netdata-manager/config.yaml ]; do sleep 0.2; done
  connect
}

case_kickstart() { # clean deb rpm
  local claim=(--claim-rooms a-room --claim-token)
  publish_packages new
  mkdir -p /etc/netdata-manager
  echo 'updates: true' > /etc/netdata-manager/config.yaml
  connect
  with 0 kickstart --stable-channel "${claim[@]}" one
  answers_now
  same "the version" "${new}" "$(version_of netdata)"
  claimed_with one
  # Kickstart can run without the rights of root, and then asks only for some commands for them.
  check "every user can see that it answers" sh -c 'chroot --userspec=65534:65534 --groups= / nd-manager status --json | grep "^    \"answers\": true"'
  updates_are on
  check "no statistics are sent" test -f /etc/netdata/.opt-out-from-anonymous-statistics
  same "the settings are those of before" "updates: true" "$(head -1 /etc/netdata-manager/config.yaml)"

  publish_packages newer
  with 0 kickstart "${claim[@]}" two
  same "the version" "${newer}" "$(version_of netdata)"
  within 30 release_answers
  report "the Agent answers" $?
  claimed_with two

  # Old settings go, so these are new ones.
  (while [ -e /etc/netdata-manager/config.yaml ]; do sleep 0.2; done && connect_later) &
  with 0 kickstart --stable-channel --no-updates --reinstall-clean
  answers_now
  same "the version" "${newer}" "$(version_of netdata)"
  same "the settings" "updates: package" "$(head -1 /etc/netdata-manager/config.yaml)"
  updates_are off
  check "nothing is claimed" test ! -e /etc/netdata/claim.conf
  check "netdata.conf or what the package brings is there" test -e /etc/netdata/edit-config

  with 0 kickstart --uninstall
  same "the package is gone" "" "$(version_of netdata 2> /dev/null | grep -v 'not installed')"
  same "nothing runs" "" "$(all_running)"
  same "nothing is left" "" "$(ls -d /etc/netdata /etc/netdata-manager /var/{lib,cache,log}/netdata "${state}" /usr/sbin/nd-manager 2> /dev/null)"
}
# While an image is made, no service manager runs.
# As .github/scripts/agent-release/finish.sh makes them, for this processor and another one.
add_releases() { # LAYOUT
  local arch
  for arch in "$(uname -m)" other; do
    tar -c -f "/mirror/netdata-release-${arch}-latest.tar" -C "/opt/t/releases/$1" oci-layout index.json blobs
  done
  sign_list
}
# The package cannot come from there, but the Agent does.
case_kickstart-offline() { # clean deb rpm
  publish_packages new
  mkdir -p /etc/netdata-manager
  echo 'updates: true' > /etc/netdata-manager/config.yaml
  connect
  with 0 kickstart --stable-channel
  answers_now
  rm -rf /mirror
  mkdir /mirror
  add_releases p301
  echo stable > /mirror/channel
  pkill -f '^/nd-manager serve'
  with 0 kickstart --offline-install-source /mirror
  check "it says that the package stays" grep "Not updating the package 'netdata'" /tmp/log
  same "the version of the package" "${new}" "$(version_of netdata)"
  same "the Agent is the new one" v3.0.1 "$(nd-manager status --json | tr -d ' \n' | sed 's/.*"active":{[^}]*"version":"\([^"]*\)".*/\1/')"
  answers_now
}
kickstart_installs() {
  publish_packages new
  mkdir -p /etc/netdata-manager
  echo 'updates: true' > /etc/netdata-manager/config.yaml
  connect
  with 0 kickstart --stable-channel "$@"
  answers_now
}
case_kickstart-nothing() { # clean deb rpm
  with 0 kickstart --uninstall
  check "it says that there is nothing" grep "nothing to uninstall" /tmp/log
  # As tools do that set up a new host.
  kickstart_installs --reinstall-clean
}
case_kickstart-dry-clean() { # clean deb rpm
  kickstart_installs
  publish_packages newer
  with 0 kickstart --stable-channel --dry-run --reinstall-clean
  same "a dry run changes nothing" "${new}" "$(version_of netdata)"
  check "and says what would happen" grep "Would attempt to uninstall" /tmp/log
  check "the Agent goes on" release_answers
}
case_kickstart-asks() { # clean deb rpm
  local uninstaller=/usr/libexec/netdata/netdata-uninstaller.sh
  kickstart_installs
  echo mine > /var/lib/netdata/marker
  echo mine > /etc/netdata/mine.conf
  # Yes to the removal and to the confirmation of the package manager, then no. "yes" ends with a signal.
  { printf 'y\ny\n'; yes n 2> /dev/null; } | sh "${uninstaller}" --yes > /tmp/log 2>&1
  same "the package is gone" "" "$(version_of netdata 2> /dev/null | grep -v 'not installed')"
  same "it asks about the metrics" 1 "$(grep -c "delete this directory '/var/lib/netdata'" /tmp/log)"
  same "what somebody keeps stays" "mine mine" "$(cat /var/lib/netdata/marker /etc/netdata/mine.conf 2>&1 | xargs)"
  check "with the database" test -d /var/cache/netdata
  get install
  # An RPM does not start its service.
  systemctl start netdata.service
  within 60 release_answers
  report "a new installation goes on with it" $?
  same "the identity file is that of before" mine "$(cat /var/lib/netdata/marker)"

  # Yes only to the package and its settings.
  sed "s/^user_input() {/&\n  case \"\$1\" in *'remove netdata?'*|*\"'\/etc\/netdata'\"*) return 0 ;; *) return 1 ;; esac/" "${uninstaller}" > /tmp/uninstaller.sh
  yes 2> /dev/null | sh /tmp/uninstaller.sh --yes > /tmp/log 2>&1
  check "the settings are gone" test ! -e /etc/netdata
  same "the metrics and the settings of nd-manager stay" "mine yes" \
    "$(cat /var/lib/netdata/marker) $([ -s /etc/netdata-manager/config.yaml ] && echo yes)"
  get install
  check "a new installation has all its files" test -e /etc/netdata/.install-type -a -e /etc/netdata/edit-config
}
case_kickstart-failed() { # clean deb rpm
  kickstart_installs
  use_drop_in broken 'ExecStartPre=/bin/false\nRestart=no'
  systemctl restart netdata.service 2> /dev/null
  same "the service has failed" failed "$(property ActiveState)"
  publish_packages newer
  with 1 kickstart
  check "it does not say that all is well" fails grep "Successfully updated" /tmp/log
  same "the package is updated" "${newer}" "$(version_of netdata)"
  rm /etc/systemd/system/netdata.service.d/broken.conf
  systemctl daemon-reload
  with 0 kickstart
  check "it starts the service again" release_answers

  # Without the file, the package tells what is installed.
  rm /etc/netdata/.install-type
  allowed_output='install-type: remove failed'
  with 0 kickstart --uninstall
  same "the package is gone" "" "$(version_of netdata 2> /dev/null | grep -v 'not installed')"
  same "nothing runs" "" "$(all_running)"
}
case_kickstart-chroot() { # nothing deb rpm
  publish_packages new
  # Of the host.
  mkdir -p /run/systemd/system
  kickstart --help > /dev/null
  allowed_output='Failed to connect to\|^W: Symlinking file'
  with 0 kickstart --stable-channel
  check "it says that nothing runs" grep "no service manager runs on this system" /tmp/log
}
# The browser of DEM, 300 MB, which prepare-image.sh leaves out: put its package into /old for this case.
with_dem_runtime() {
  local file
  file=$(find /old -name 'netdata-dem-runtime*' | head -1)
  [ -n "${file}" ] || not_tested "the image has no netdata-dem-runtime"
  # Without namespaces for users, its browser cannot be tried here, and it says so.
  if [ ${format} = deb ]; then with any apt-get install -y -q "${file}"; else with any dnf install -y "${file}"; fi
  check "the runtime is there" test -d /usr/lib/netdata/dem-runtime
  within 60 agent_answers
  report "the old Agent runs" $?
  # dpkg says that a script of the earlier package failed, and goes on.
  allowed_output='old netdata-dem-runtime package pre-removal script'
}
dem_runtime_is_gone() {
  same "the runtime of the earlier version is gone" "" "$(ls -d /usr/lib/netdata/dem-runtime /run/netdata-dem-runtime 2> /dev/null)"
}
case_dem-runtime() { # old deb rpm
  use_the_agent
  with_dem_runtime
  # The Agent runs again, but not because its service is enabled.
  systemctl --quiet disable netdata.service
  offer new
  # Without a removal, as an administrator does it, and as automatic updates do.
  if [ ${format} = deb ]; then with 0 apt-get upgrade -y -q; else with 0 dnf upgrade -y; fi
  cp /tmp/log /tmp/upgrade
  same "the version" "${new}" "$(version_of netdata)"
  # The scripts of the earlier package have not stopped it.
  in_between "$(pid)"
  complete_migration disabled
  dem_runtime_is_gone
  check "it says how to get another" grep 'netdata-dem-runtime.sh install' /tmp/upgrade
}
case_kickstart-dem-runtime() { # old deb rpm
  with_dem_runtime
  # That of 2.13 gets the newest one first, which will accept version 3 by itself one day.
  cat /netdata-updater.sh > "${updater}"
  echo "NETDATA_ACCEPT_MAJOR_VERSIONS='1 2 3'" >> /etc/netdata/netdata-updater.conf
  publish_for_updater
  connect_later &
  with 0 kickstart --claim-token one --claim-rooms a-room
  same "the version" "${new}" "$(version_of netdata)"
  answers_now
  check "no migration is left" test ! -e "${before}"
  claimed_with one
  dem_runtime_is_gone
  # Without a terminal, kickstart shows nothing of the package manager.
  check "the journal names it" sh -c "journalctl -o cat -u netdata-migrate.service | grep \"Goes away: 'dem-runtime'\""
}
case_kickstart-image() { # nothing deb rpm
  publish_packages new
  with 0 kickstart --stable-channel
  check "it says that nothing runs" grep "no service manager runs on this system" /tmp/log
  same "the version" "${new}" "$(version_of netdata)"
  same "nothing runs" "" "$(all_running)"
}
# For the updater of the earlier packages.
publish_for_updater() {
  local channel
  publish_packages new
  offer new
  # The updater of 2.13.1 asks there too.
  for channel in stable nightly; do
    mkdir -p "/srv/site/artifacts.netdata.cloud/${channel}/latest"
    echo "v${new}" > "/srv/site/artifacts.netdata.cloud/${channel}/latest/Version"
  done
  sed -i 's,https://\(repository\|artifacts\).netdata.cloud,http://127.0.0.1:8099/\1.netdata.cloud,' "${updater}"
}
# With today's command to install and claim, on a system with the earlier packages.
case_kickstart-upgrade() { # old deb rpm
  publish_for_updater
  connect_later &
  with 0 kickstart --claim-token one --claim-rooms a-room
  same "the version" "${new}" "$(version_of netdata)"
  answers_now
  check "no migration is left" test ! -e "${before}"
  claimed_with one
}
case_kickstart-upgrade-disabled() { # old deb rpm
  publish_for_updater
  systemctl disable --now netdata.service 2> /dev/null
  connect_later &
  # Kickstart itself waits 60 seconds for a service that does not run.
  patience=180 with 0 kickstart
  same "the version" "${new}" "$(version_of netdata)"
  same "it stays off" "disabled inactive" "$(enabled) $(property ActiveState)"
  check "it says so" grep "The service 'netdata' does not run" /tmp/log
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

# archive-checks.sh uses the tools above.
[ "${BASH_SOURCE[0]}" = "$0" ] || return 0

case "${1:-}" in
  list) cases | awk -v format="$2" '{ for (i = 3; i <= NF; i++) if ($i == format) print $1 }' ;;
  needs)
    needs=$(cases | awk -v name="$2" '$1 == name { print $2 }')
    [ -n "${needs}" ] || { echo "there is no case '$2'" >&2; exit 1; }
    echo "${needs}"
    ;;
  run)
    declare -F "case_$2" > /dev/null || { echo "there is no case '$2'" >&2; exit 1; }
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
