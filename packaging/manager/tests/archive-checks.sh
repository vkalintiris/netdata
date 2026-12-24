#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# The cases of run-archive.sh. 'run CASE' runs one in its container.
#
# The variables are those of package-checks.sh, which also calls what is defined here again.
# shellcheck disable=SC1091,SC2016,SC2034,SC2154,SC2329

# shellcheck source=package-checks.sh
. "$(dirname "$0")/package-checks.sh"

share=/usr/share/netdata-manager
list=${share}/installed
static_agent='^/opt/netdata/bin/srv/netdata'

if [ -d /run/systemd/system ]; then init=systemd
elif [ -e /run/openrc/softlevel ]; then init=openrc
elif [ "$(cat /proc/1/comm)" = runit ]; then init=runit
elif [ "$(cat /proc/1/comm)" = dinit ]; then init=dinit
else init=none
fi

# ---------------------------------------------------------------------------------------------------------------------
# Tools

# Those of package-checks.sh ask a package manager.
version_of() { sed -n 's/^version v//p' "${list}" 2> /dev/null; }
newer=3.0.1
users_exist() {
  id netdata && id netdata-fetch || return
  # BusyBox names the user as a member of its own group too.
  [ "$(id -G netdata-fetch | tr ' ' '\n' | sort -u)" = "$(id -g netdata-fetch)" ] && [ "$(id -gn netdata-fetch)" = netdata-fetch ]
}

# As the updater of static installations: see update_static in it.
run_archive() { # new | newer [OPTION]...
  local which=$1
  shift
  mkdir -p /var/tmp/updater
  env TMPDIR=/var/tmp/updater sh /packages/"${which}"/*.gz.run --accept -- "$@"
}
updater_options=(--stable-channel --certificates check --certificate-test-url https://app.netdata.cloud)

service() { # start | stop | restart | status
  case ${init} in
    systemd) if [ "$1" = status ]; then active; else systemctl "$1" netdata.service; fi ;;
    openrc) rc-service netdata "$1" ;;
    # Its status is 0 for a service that is down.
    runit) if [ "$1" = status ]; then sv status netdata | grep -q '^run:'; else sv -w 60 "$1" netdata; fi ;;
    dinit) case "$1" in status) dinitctl is-started netdata ;; start) dinitctl start netdata ;; *) dinitctl "$1" --ignore-unstarted netdata ;; esac ;;
    none) "$(service_script)" "$1" ;;
  esac
}
service_script() { if [ -e /etc/init.d/netdata ]; then echo /etc/init.d/netdata; else echo "${share}/init.d"; fi; }
manager_pid() { pgrep -f '^/nd-manager nd-manager run |^nd-manager run ' | head -1; }
is_new_service() { [ -n "$(manager_pid)" ]; }
starts_with_system() {
  case ${init} in
    systemd) [ "$(enabled)" = enabled ] ;;
    openrc) rc-update show default | grep -q '^ *netdata ' ;;
    runit) [ -e /var/service/netdata/run ] ;;
    dinit) [ -e /etc/dinit.d/boot.d/netdata ] ;;
    none) true ;;
  esac
}
static_alive() { pgrep -f "${static_agent}" > /dev/null; }
service_log() { if [ ${init} = systemd ]; then journalctl -o cat -u 'netdata*'; else cat /var/log/netdata-manager.log; fi; }

# The registry of the tests, for the service too.
sources() {
  mkdir -p /etc/netdata-manager
  [ -e /etc/netdata-manager/config.yaml ] || echo 'updates: true' > /etc/netdata-manager/config.yaml
  connect
}
no_leftovers() { find / -xdev \( -path /proc -o -path "${state}" -o -path /etc/netdata-manager -o -path /tmp -o -path /opt/t \) -prune -o \( -name '*.new' -o -name '.netdata-write-test*' \) -print; }

# Not all systems have diff, or a stat with these options.
differences() { comm -3 <(sort "$1") <(sort "$2"); }
if ! stat -c %a / > /dev/null 2>&1; then
  stat() { busybox.static stat "$@"; }
fi

# Every file and what it has, but not the times of directories.
snapshot() {
  find /usr /etc /var/lib /opt/netdata -xdev \( -path /var/lib/rpm -o -name supervise -o -path '/opt/netdata/var' -o -name '*.log' \) -prune -o ! -type d \
    -printf '%y %m %U:%G %s %T@ %p %l\n' -o -printf '%y %m %U:%G %p\n' 2> /dev/null | sort -k 4
}
nothing_changed() { # WHAT
  snapshot > /tmp/snapshot-now
  # The service writes there all the time.
  differences /tmp/snapshot /tmp/snapshot-now | grep -v " ${state}/" > /tmp/changed
  same "$1" "" "$(head -c 400 /tmp/changed)"
}
refused() { # EXPECTED_STATUS WORDS COMMAND...
  local status=$1 words=$2
  shift 2
  snapshot > /tmp/snapshot
  with "${status}" "$@"
  check "it says why" grep -E "${words}" /tmp/log
  nothing_changed "nothing was changed"
}

installed_right() { # VERSION [STATE]
  local kind mode sum path wrong=
  same "the version" "$1" "$(version_of netdata)"
  same "the state of the list" "${2:-complete}" "$(sed -n 's/^state //p' "${list}")"
  while read -r kind mode sum path; do
    case ${kind} in
      file) [ "$(sha256sum < "${path}" | cut -d ' ' -f 1) 0$(stat -c '%a %u:%g' "${path}")" = "${sum} ${mode} 0:0" ] || wrong="${wrong} ${path}" ;;
      link) [ "$(readlink "${path}")" = "${sum}" ] || wrong="${wrong} ${path}" ;;
      conf | dir) [ -e "${path}" ] || wrong="${wrong} ${path}" ;;
    esac
  done < "${list}"
  same "all files are right" "" "${wrong}"
  same "nothing is left behind" "" "$(no_leftovers)"
  check "the users exist" users_exist
  no_privileged_files
}
# With a release that answers.
works() {
  within 90 release_answers
  report "the Agent of the release answers" $? "$(service_log | tail -1)"
}
stops_and_starts() {
  service stop > /tmp/out 2>&1
  report "the service stops" $? "$(tail -1 /tmp/out)"
  within 20 fails static_alive
  within 20 fails is_new_service
  same "nothing runs" "" "$(all_running | grep -v runsv)"
  service start > /tmp/out 2>&1
  report "the service starts" $? "$(tail -1 /tmp/out)"
}
removed() { # what must be gone
  local path
  same "nothing of the archive is left" "" "$(for path in $(awk '/^(file|link|conf) / { print $4 }' /tmp/list) "${share}" "${state}" /var/log/netdata-manager.log; do
    [ ! -e "${path}" ] && [ ! -L "${path}" ] || echo "${path}"
  done)"
  # tmpfiles.d of another package can have it too.
  same "nor of its directories" "" "$(find /usr /etc/systemd -name '*netdata*' ! -path '/usr/share/*/netdata*' 2> /dev/null | tr '\n' ' ')"
  same "nor links of a service" "" "$(find /etc /var/service/ -name '*netdata*' -type l 2> /dev/null)"
}
remove_it() {
  cp "${list}" /tmp/list
  with 0 sh "${share}/install.sh" --remove
}

# The static installation of the tests, also without systemd.
static_service() {
  local pidfile=/opt/netdata/var/run/netdata/netdata.pid
  mkdir -p "${pidfile%/*}" /run/netdata
  case ${init} in
    systemd) install_static ;;
    *)
      [ ! -d /etc/periodic ] || mkdir -p /etc/cron.daily
      systemctl() { :; }
      install_static
      unset -f systemctl
      rm -rf /usr/lib/systemd/system/netdata.service
      ;;
  esac
  [ ! -e /static.run ] || return
  case ${init} in
    openrc)
      rm -rf /etc/cron.daily
      sed -i 's,/etc/cron.daily,/etc/periodic/daily,' /opt/netdata/usr/libexec/netdata/netdata-updater.sh
      ln -s /opt/netdata/usr/libexec/netdata/netdata-updater.sh /etc/periodic/daily/netdata-updater
      printf '#!/sbin/openrc-run\ncommand=/opt/netdata/bin/netdata\ncommand_background=yes\npidfile=%s\n' "${pidfile}" > /etc/init.d/netdata
      chmod +x /etc/init.d/netdata
      # What this has is read by the new script too.
      printf 'NETDATA_PIDFILE="%s"\n' "${pidfile}" > /etc/conf.d/netdata
      rc-update --quiet add netdata default
      rc-service netdata start > /dev/null
      ;;
    runit)
      mkdir -p /etc/sv/netdata
      printf '#!/bin/sh\nmkdir -p %s\necho $$ > %s\nexec /opt/netdata/bin/netdata\n' "${pidfile%/*}" "${pidfile}" > /etc/sv/netdata/run
      chmod +x /etc/sv/netdata/run
      ln -s /etc/sv/netdata /var/service/
      ;;
    dinit)
      printf 'type = process\ncommand = /opt/netdata/bin/netdata\n' > /etc/dinit.d/netdata
      dinitctl enable netdata > /dev/null
      ;;
    none) start_static_alone ;;
  esac
  within 20 static_alive
  report "the static Agent runs" $?
}
start_static_alone() {
  # It writes its own pid, as the Agent does.
  setsid sh -c 'echo $$ > /opt/netdata/var/run/netdata/netdata.pid; exec /opt/netdata/bin/netdata' < /dev/null > /dev/null 2>&1 &
  within 5 static_alive
}
static_pid() { pgrep -f "${static_agent}" | head -1; }

restart_system() { # Never returns
  sync
  touch /var/tmp/restarted
  [ "${failed}" -ne 0 ] || exit 75
}

# 'sed -i' differs between systems.
edit() { # EXPRESSION FILE
  sed "$1" "$2" > /tmp/edited && cat /tmp/edited > "$2"
}

# ---------------------------------------------------------------------------------------------------------------------
# Cases. The comment says what its container has, and which systems have the case. booted: the service manager of the image
# runs. nothing: none runs. old: the earlier packages

case_fresh() { # booted systemd other
  local first
  if [ ! -e /var/tmp/restarted ]; then
    sources
    with 0 run_archive new "${updater_options[@]}" --disable-telemetry
    check "it names the way to look" grep -q 'nd-manager status' /tmp/log
    installed_right 3.0.0
    check "it starts with the system" starts_with_system
    check "no migration is pending" test ! -e "${before}"
    check "no statistics are sent" test -f /etc/netdata/.opt-out-from-anonymous-statistics
    same "the installation type" manual-static "$(. /etc/netdata/.install-type && echo "${INSTALL_TYPE}")"
    updates_are off
    works
    ! command -v logrotate > /dev/null || check "logrotate accepts its file" logrotate -d /etc/logrotate.d/netdata
    [ ${init} != systemd ] || check "systemd accepts the units" units_are_right

    # The same again, such as from a daily job.
    first=$(manager_pid)
    snapshot > /tmp/snapshot
    with 0 run_archive new "${updater_options[@]}"
    same "the same nd-manager goes on" "${first}" "$(manager_pid)"
    snapshot > /tmp/snapshot-now
    differences /tmp/snapshot /tmp/snapshot-now | grep -v "${list} \$\|${state}" > /tmp/changed
    same "no file was written again" "" "$(head -5 /tmp/changed)"
    stops_and_starts
    works
    if [ ${init} != none ]; then restart_system; return; fi
  fi
  [ ${init} = none ] || within 40 is_new_service
  report "it runs after a restart of the system" $?
  works
  echo mine > /var/lib/netdata/marker
  "${updater:?}" --enable-auto-updates > /dev/null
  updates_are on
  remove_it
  same "nothing runs" "" "$(all_running)"
  removed
  same "no daily job" "" "$(find /etc -name 'netdata-updater*')"
  check "the state stays" test -s /var/lib/netdata/marker
  check "the configuration stays" test -s /etc/netdata-manager/config.yaml
  with 1 run_archive new --remove
  # As if it had never been here.
  with 0 run_archive new
  installed_right 3.0.0
  connect
  works
}

# Without systemctl or anything like it.
case_no-manager() { # nothing systemd other
  rm -rf /usr/bin/systemctl /bin/systemctl /etc/init.d /sbin/rc-service /sbin/rc-update
  case_fresh
}
case_sysv() { # nothing systemd
  command -v update-rc.d > /dev/null || not_tested "there is no update-rc.d"
  rm -rf /usr/bin/systemctl /sbin/init
  case_fresh
  check "it is the script for the system" test -x /etc/init.d/netdata
  check "it starts with the system" ls /etc/rc3.d/S*netdata
}
# While an image is made, systemd does not run.
case_image() { # nothing systemd
  with 0 run_archive new --dont-start-it
  installed_right 3.0.0
  same "nothing runs" "" "$(all_running)"
  check "systemd will start it" test -L /etc/systemd/system/multi-user.target.wants/netdata.service
}

case_update() { # booted systemd other
  local first
  sources
  with 0 run_archive new
  works
  first=$(manager_pid)
  # Something that the newer one does not have, and something that somebody changed.
  echo old > /usr/libexec/netdata/gone
  echo "file 0644 $(sha256sum < /usr/libexec/netdata/gone | cut -d ' ' -f 1) /usr/libexec/netdata/gone" >> "${list}"
  echo '# mine' >> /etc/logrotate.d/netdata
  with 0 run_archive newer --dont-start-it
  installed_right 3.0.1 not-restarted
  same "with --dont-start-it, the old one goes on" "${first}" "$(manager_pid)"
  with 0 run_archive newer --dont-start-it
  installed_right 3.0.1 not-restarted
  with 0 run_archive newer
  installed_right 3.0.1
  within 20 is_new_service
  fails [ "$(manager_pid)" = "${first}" ]
  report "the new one runs" $? "${first} -> $(manager_pid)"
  works
  check "a file of before is gone" test ! -e /usr/libexec/netdata/gone
  same "a changed file stays" "# mine" "$(tail -1 /etc/logrotate.d/netdata)"
  refused 3 'newer than v3.0.0' run_archive new
  same "the service goes on" 1 "$(pgrep -f '^/nd-manager nd-manager run ' | grep -c .)"

  service stop > /dev/null 2>&1
  with 0 run_archive newer --dont-start-it
  same "a stopped service stays stopped" "" "$(all_running | grep -v runsv)"
  remove_it
  check "the changed file is still there" grep '# mine' /etc/logrotate.d/netdata
}

case_refusals() { # booted systemd other
  static_service
  local old
  old=$(static_pid)
  mkdir -p /tmp/fake
  printf '#!/bin/sh\n[ "$1" != -m ] || { echo sparc64; exit; }\necho Linux\n' > /tmp/fake/uname
  chmod +x /tmp/fake/uname
  PATH=/tmp/fake:${PATH} refused 3 'for the processor x86_64' run_archive new
  rm /tmp/fake/uname

  for name in dpkg-query rpm pacman apk; do
    printf '#!/bin/sh\necho installed netdata\n' > "/tmp/fake/${name}"
    chmod +x "/tmp/fake/${name}"
    PATH=/tmp/fake:${PATH} refused 3 "package 'netdata' is installed" run_archive new
    rm "/tmp/fake/${name}"
  done

  mkdir -p /etc/logrotate.d
  chmod o+w /etc/logrotate.d
  refused 3 'users other than root can change /etc/logrotate.d' run_archive new
  chmod 0755 /etc/logrotate.d
  chown 1000 /etc/logrotate.d
  refused 3 'users other than root can change /etc/logrotate.d' run_archive new
  chown 0 /etc/logrotate.d

  mount --bind /usr /usr && mount -o remount,ro,bind /usr
  report "/usr cannot be written now" $? "$(touch /usr/x 2>&1)"
  refused 3 'cannot write to /usr' run_archive new
  umount -l /usr

  setpriv --reuid 12345 --clear-groups true 2> /dev/null &&
    with 1 setpriv --reuid 12345 --clear-groups env TMPDIR=/tmp sh /packages/new/*.gz.run --accept
  # Also without makeself, which does not let others come this far.
  unpack new /tmp/unpacked
  chmod -R a+rX /tmp/unpacked
  setpriv --reuid 12345 --clear-groups true 2> /dev/null &&
    with 1 setpriv --reuid 12345 --clear-groups sh /tmp/unpacked/tree/usr/share/netdata-manager/install.sh &&
    check "it says why" grep 'only root can' /tmp/log
  # As on a processor or a kernel that is too old for it.
  local program=/tmp/unpacked/tree/usr/sbin/nd-manager old_sum
  old_sum=$(sha256sum < "${program}" | cut -d ' ' -f 1)
  printf '#!/bin/sh\nexit 1\n' > "${program}"
  sed "s/${old_sum}/$(sha256sum < "${program}" | cut -d ' ' -f 1)/" /tmp/unpacked/files > /tmp/files
  cp /tmp/files /tmp/unpacked/files
  refused 3 'cannot run on this system' sh /tmp/unpacked/tree/usr/share/netdata-manager/install.sh
  with 1 run_archive new --certificates wrong
  # It asks about the license, and nobody answers.
  with 1 timeout 20 sh /packages/new/*.gz.run < /dev/null
  with 1 sh /tests/../packages/new/*.gz.run --accept -- --remove
  same "the static Agent goes on" "${old}" "$(static_pid)"
  check "and can be taken over still" test ! -e /usr/sbin/nd-manager
}

# The packages of before, and those of now.
case_packages() { # old systemd
  mkdir -p /var/tmp/updater
  # They start nothing in the background, whose files would look changed.
  systemctl stop netdata.service
  refused 3 "package 'netdata' is installed" run_archive new
}
case_package-after() { # booted systemd
  sources
  with 0 run_archive new
  works
  if [ -d /packages/deb ] && command -v dpkg > /dev/null; then with 0 dpkg -i --force-depends /packages/deb/netdata_3*.deb
  elif command -v rpm > /dev/null; then with 0 rpm -U --nodeps /packages/rpm/netdata-3*.rpm
  else not_tested "there is no package for this system"
  fi
  works
  refused 3 'belongs to the package' sh "${share}/install.sh" --remove
  refused 3 "package 'netdata' is installed" run_archive newer
}

# The links and files that the user of the Agent can have put into /etc/netdata.
case_links() { # booted systemd other
  local name
  mkdir -p /etc/netdata /victims/directory
  for name in edit-config .install-type .opt-out-from-anonymous-statistics; do
    echo mine > "/victims/${name}"
    ln -s "/victims/${name}" "/etc/netdata/${name}.new"
  done
  ln -s /victims/directory /etc/netdata/edit-config
  ln -s /victims/none /etc/netdata/.opt-out-from-anonymous-statistics
  ln -s /victims/none /etc/netdata/ssl
  ln -s /victims/none /var/log/netdata-manager.log
  ln -s /victims/none /etc/netdata/.netdata-write-test
  chown -R 1234 /etc/netdata
  chmod 0775 /etc/netdata
  sources
  # The container has it, for the Agent.
  unset DISABLE_TELEMETRY
  with 0 run_archive new --disable-telemetry
  same "no file was changed through a link" "mine mine mine" "$(cat /victims/edit-config /victims/.i* /victims/.o* | tr '\n' ' ' | sed 's/ $//')"
  same "or made" "" "$(find /victims -newer /victims/.opt-out-from-anonymous-statistics -type f; ls -A /victims/directory; ls /victims/none 2> /dev/null)"
  same "only root changes /etc/netdata now" "0 755" "$(stat -c '%u %a' /etc/netdata)"
  check "it has the program" test -f /etc/netdata/edit-config
  works
  # dinit opens the file itself, and only install.sh looks at it there.
  if [ ${init} != dinit ]; then
    rm -f /var/log/netdata-manager.log
    ln -s /victims/none /var/log/netdata-manager.log
    service restart > /dev/null 2>&1
    works
    check "nor is one made at the next start" test ! -e /victims/none
  fi
}

case_dont-start() { # booted systemd other
  local old
  static_service
  old=$(static_pid)
  service stop > /dev/null 2>&1
  [ ${init} != none ] || kill "${old}"
  within 20 fails static_alive
  with 0 run_archive new "${updater_options[@]}" --dont-start-it
  installed_right 3.0.0
  same "nothing runs" "" "$(all_running | grep -v runsv)"
  same "what the migration finds" "static /opt/netdata" "$(grep -v '^#' "${before}")"
  service start > /tmp/out 2>&1
  report "the service starts" $? "$(tail -1 /tmp/out)"
  within 30 static_alive
  report "with the static Agent" $?
  static_moves
}

static_moves() {
  connect
  within 150 test ! -e "${before}"
  report "the migration ends" $? "$(service_log | tail -1)"
  works
  same "the identity" 0-1-2-3 "$(cat /var/lib/netdata/registry/netdata.public.unique.id)"
  same "the metrics" metrics "$(cat /var/cache/netdata/marker)"
  same "no old Agent is left" "" "$(static_pid)"
  same "no program there has the rights of root" "" "$(find /opt/netdata -xdev -type f -perm /6000 ! -path '/opt/netdata/var/*')"
  check "it starts with the system" starts_with_system
}

names_the_browser_runtime() { service_log | grep -q "browser runtime of DEM still uses files in /opt/netdata"; }

case_static() { # booted systemd other
  local old rotated
  if [ ! -e /var/tmp/restarted ]; then
    static_service
    # Not all images have the directory.
    rotated=$(ls /etc/logrotate.d/netdata 2> /dev/null)
    # It was taken over once, and somebody uses it again.
    touch /opt/netdata/.moved-to-nd-manager
    echo "INSTALL_TYPE='kickstart-static'" > /opt/netdata/etc/netdata/.install-type
    mkdir -p /opt/netdata/var/lib/netdata/dem/runtime/generations/1
    old=$(static_pid)
    with 0 run_archive new "${updater_options[@]}"
    installed_right 3.0.0
    same "what the migration finds" "static /opt/netdata" "$(grep -v '^#' "${before}")"
    [ -z "${rotated}" ] || check "logrotate has the new file, and the one of before is there" \
      grep -l /opt/netdata/ /etc/logrotate.d/netdata.dpkg-old
    same "the installation type" kickstart-static "$(. /etc/netdata/.install-type && echo "${INSTALL_TYPE}")"
    within 20 static_alive
    report "the static Agent runs" $?
    # runit and dinit have to stop it first.
    [ ${init} = runit ] || [ ${init} = dinit ] || same "it was not restarted" "${old}" "$(static_pid)"
    check "nd-manager works on it" is_new_service_or_unit
    # What the updater does next.
    check "the updater can write its file" sh -c 'echo x > /opt/netdata/etc/netdata/.install-type'
    # The daily job of the static installation comes again.
    old=$(static_pid)
    with 0 run_archive new "${updater_options[@]}"
    same "a second run changes nothing" "${old}" "$(static_pid)"
    if [ ${init} != none ]; then restart_system; return; fi
  fi
  within 40 static_alive
  report "the static Agent runs after a restart of the system" $?
  same "there is one" 1 "$(pgrep -f "${static_agent}" | grep -c .)"
  static_moves
  within 10 names_the_browser_runtime
  report "it names the browser runtime that still needs /opt/netdata" $?
  [ ${init} = systemd ] || check "the logs are rotated in the new place" fails grep /opt/netdata /etc/logrotate.d/netdata
  updates_are on
  same "the job is that of nd-manager" "${updater}" "$(readlink -f "$(find /etc/cron.daily /etc/periodic/daily -name 'netdata-updater*' 2> /dev/null | head -1)")"
  stops_and_starts
  works
  remove_it
  same "nothing runs" "" "$(all_running)"
  removed
  check "the state stays" test -s /var/lib/netdata/registry/netdata.public.unique.id
}
is_new_service_or_unit() { if [ ${init} = systemd ]; then active netdata-migrate.service; else within 20 is_new_service; fi; }

# As before systemd 230, which has no option '--value'.
use_old_systemctl() {
  mv /usr/bin/systemctl /usr/bin/systemctl.new
  cat > /usr/bin/systemctl << 'END'
#!/bin/sh
for word in "$@"; do
  [ "${word}" != --value ] || { echo "systemctl: unrecognized option '--value'" >&2; exit 1; }
done
exec /usr/bin/systemctl.new "$@"
END
  chmod +x /usr/bin/systemctl
}
case_static-lib() { # booted systemd
  static_service
  move_static_units
  with 0 run_archive new
  within 20 static_alive
  report "the static Agent runs" $?
  # The way back needs a unit.
  remove_it
  within 20 static_alive
  report "it runs after the removal" $?
  check "and starts with the system" starts_with_system
  with 0 run_archive new
  static_moves
  own_units
  stops_and_starts
  works
}
case_static-old-systemd() { # booted systemd
  static_service
  # Without this file, a static installation counts even if nobody can say what runs.
  touch /opt/netdata/.moved-to-nd-manager
  use_old_systemctl
  with 0 run_archive new "${updater_options[@]}"
  mv /usr/bin/systemctl.new /usr/bin/systemctl
  same "what the migration finds" "static /opt/netdata" "$(grep -v '^#' "${before}")"
  static_moves
}

# OpenRC can have a supervisor for the Agent, which starts it again whenever it ends.
case_static-supervised() { # booted other
  local old
  [ ${init} = openrc ] || not_tested "only OpenRC has it"
  static_service
  rc-service netdata stop
  printf '#!/sbin/openrc-run\ncommand=/opt/netdata/bin/netdata\n' > /etc/init.d/netdata
  printf 'command_args="-D"\npidfile=/run/supervised.pid\nsupervisor=supervise-daemon\nrespawn_delay=1\n' > /etc/conf.d/netdata
  rc-service netdata start
  within 10 static_alive
  report "the static Agent runs" $?
  old=$(static_pid)
  check "with a supervisor" pgrep -f 'supervise-daemon netdata .*/opt/netdata'
  # The copy has to take longer than the supervisor needs.
  mkdir -p /opt/netdata/var/cache/netdata/many
  (cd /opt/netdata/var/cache/netdata/many && seq 40000 | xargs touch)
  with 0 run_archive new
  same "the static Agent goes on" "${old}" "$(static_pid)"
  check "without that supervisor" fails pgrep -f 'supervise-daemon netdata .*/opt/netdata'
  connect
  within 150 test ! -e "${before}"
  report "the migration ends" $? "$(service_log | tail -3)"
  works
  sleep 3
  same "the static Agent stays away" "" "$(static_pid)"
}

# The static installer does not know each place where OpenRC can be, and then it only starts the Agent.
case_static-alone() { # booted systemd other
  local old
  static_service
  case ${init} in
    systemd) systemctl disable --now netdata.service 2> /dev/null ;;
    openrc) rc-service netdata stop && rc-update --quiet del netdata default ;;
    runit) rm /var/service/netdata && sv force-shutdown /etc/sv/netdata ;;
    dinit) dinitctl stop netdata && dinitctl disable netdata && dinitctl unload netdata ;;
    none) kill "$(static_pid)" ;;
  esac > /tmp/out 2>&1
  rm -rf /usr/lib/systemd/system/netdata.service /etc/init.d/netdata /etc/sv/netdata /etc/dinit.d/netdata
  [ ${init} != systemd ] || systemctl daemon-reload
  within 20 fails static_alive
  start_static_alone
  old=$(static_pid)
  with 0 run_archive new
  same "the static Agent goes on" "${old}" "$(static_pid)"
  same "what the migration finds" "static /opt/netdata" "$(grep -v '^#' "${before}")"
  static_moves
}

mirror() { # What a mirror has, in /mirror
  local archive
  mkdir -p /mirror
  archive=$(basename /packages/new/*.gz.run)
  cp "/packages/new/${archive}" /mirror/
  cp "/packages/new/${archive}" "/mirror/netdata-$(uname -m)-latest.gz.run"
  (cd /mirror && for name in *.run; do echo "${name} $(wc -c < "${name}") $(sha256sum < "${name}" | cut -d ' ' -f 1)"; done > Manifest)
  echo stable > /mirror/channel
}
# The files of a release, with a signed list and served, as the updater of nd-manager needs them.
publish() { # new | newer [VERSION]
  local archive
  rm -rf /mirror
  mkdir /mirror
  archive=$(basename "/packages/$1"/*.gz.run)
  # Only this name is where the newest release is.
  cp "/packages/$1/${archive}" "/mirror/netdata-$(uname -m)-latest.gz.run"
  archive=${archive%.gz.run}
  echo "${2:-${archive##*-}}" > /mirror/Version
  sign_list
  serve_files /mirror
}
sign_list() {
  (cd /mirror && for name in *; do
    case ${name} in Manifest*) ;; *) echo "${name} $(wc -c < "${name}") $(sha256sum < "${name}" | cut -d ' ' -f 1)" ;; esac
  done > /tmp/Manifest && mv /tmp/Manifest . && /nd-manager sign Manifest Manifest.sig)
}
update_job() { "${updater}" --not-running-from-cron; }
not_updated() { # WHY WORDS
  snapshot > /tmp/snapshot
  with 1 update_job
  check "$1" grep "$2" /tmp/log
  nothing_changed "nothing was changed"
}
case_update-job() { # booted systemd other
  local first conf=/etc/netdata/netdata-updater.conf
  sources
  with 0 run_archive new
  works
  first=$(manager_pid)
  echo 'NETDATA_ARTIFACT_URL_PREFIX=http://127.0.0.1:8099/' > "${conf}"

  publish new
  snapshot > /tmp/snapshot
  with 0 update_job
  same "it is silent when there is nothing to do" "" "$(cat /tmp/log)"
  nothing_changed "and changes nothing"

  publish newer v3.0.1-20-nightly
  not_updated "a nightly for a system that follows 'stable'" "has the nightly v3.0.1-20-nightly"
  publish newer
  rm /mirror/Manifest.sig
  not_updated "a list without a signature" "cannot download .*Manifest.sig"
  cp /opt/t/manifest.other /mirror/Manifest.sig
  not_updated "a signature of somebody else" "no valid signature"
  sign_list
  echo x >> /mirror/Manifest
  not_updated "a changed list" "no valid signature"
  publish newer
  printf changed | dd of="/mirror/netdata-$(uname -m)-latest.gz.run" bs=1 seek=20000 conv=notrunc 2> /dev/null
  not_updated "a changed archive" "latest.gz.run is damaged"
  publish newer
  dd if=/dev/null of="/mirror/netdata-$(uname -m)-latest.gz.run" bs=1 seek=20000 2> /dev/null
  not_updated "a shorter archive" "latest.gz.run is damaged"
  rm "/mirror/netdata-$(uname -m)-latest.gz.run"
  sign_list
  not_updated "a release without this processor" "does not have netdata-"
  publish newer '$(touch /tmp/run)'
  not_updated "a strange version" "which this does not know"
  check "which nobody runs" test ! -e /tmp/run
  publish newer v4.0.0
  not_updated "a new major version" "NETDATA_ACCEPT_MAJOR_VERSIONS='4' in ${conf}"
  publish newer
  chown netdata "${conf}"
  echo 'touch /tmp/run' >> "${conf}"
  with any env NETDATA_ARTIFACT_URL_PREFIX=http://127.0.0.1:8099/none "${updater}" --not-running-from-cron
  check "it does not run what others can write" test ! -e /tmp/run
  check "and says so" grep "ignored ${conf}" /tmp/log
  chown root "${conf}"
  sed -i '/touch/d' "${conf}"
  same "the service goes on" "${first}" "$(manager_pid)"

  # In the way that it was not done until now: most images have only curl.
  if command -v wget > /dev/null && command -v curl > /dev/null; then mv "$(command -v curl)" /tmp/curl; fi
  # What comes after the size in the list is not even downloaded.
  echo x >> "/mirror/netdata-$(uname -m)-latest.gz.run"
  with 0 update_job
  same "it is silent when it works" "" "$(cat /tmp/log)"
  installed_right 3.0.1
  within 20 is_new_service
  fails [ "$(manager_pid)" = "${first}" ]
  report "the new nd-manager runs" $? "${first} -> $(manager_pid)"
  works
  same "nothing is left of the download" "" "$(ls -d /tmp/tmp.* 2> /dev/null)"

  publish new
  with 0 update_job
  same "an old list with its signature brings nothing back" 3.0.1 "$(version_of netdata)"
}
case_update-stopped() { # booted systemd other
  sources
  with 0 run_archive new
  works
  service stop > /dev/null 2>&1
  publish newer
  echo 'NETDATA_ARTIFACT_URL_PREFIX=http://127.0.0.1:8099' > /etc/netdata/netdata-updater.conf
  with 0 update_job
  installed_right 3.0.1
  sleep 5
  same "a stopped service stays stopped" "" "$(all_running | grep -v runsv)"
  # As after an installation that was interrupted.
  edit 's/^state .*/state incomplete/' "${list}"
  rm /usr/sbin/netdata
  with 0 update_job
  installed_right 3.0.1
  within 20 is_new_service
  report "an incomplete installation is completed, with its service" $?
  works
  service stop > /dev/null 2>&1
  edit 's/^state .*/state incomplete/' "${list}"
  echo 'stopped yes' >> "${list}"
  rm /usr/sbin/netdata
  with 0 update_job
  installed_right 3.0.1
  sleep 5
  same "but not if it was stopped" "" "$(all_running | grep -v runsv)"
  if [ ${init} = runit ]; then
    rm /var/service/netdata
    edit 's/^version .*/version v3.0.0/' "${list}"
    with 0 update_job
    installed_right 3.0.1
    check "a service that somebody has disabled stays disabled" test ! -e /var/service/netdata
  fi
  publish newer v4.0.0
  echo "NETDATA_ACCEPT_MAJOR_VERSIONS='4'" >> /etc/netdata/netdata-updater.conf
  edit 's/^version .*/version v3.0.0/' "${list}"
  with 0 update_job
  installed_right 3.0.1
}
can_kickstart() { [ ${init} != dinit ] || not_tested "kickstart needs tools that are not in this image"; }
case_kickstart() { # booted systemd other
  can_kickstart
  local first claim=(--claim-rooms a-room --claim-token)
  sources
  publish new
  export NETDATA_ARTIFACT_URL_PREFIX=http://127.0.0.1:8099
  within 5 test -s /mirror/Manifest.sig
  with 0 kickstart --static-only "${claim[@]}" one
  answers_now
  installed_right 3.0.0
  claimed_with one
  same "the installation type" kickstart-static "$(. /etc/netdata/.install-type && echo "${INSTALL_TYPE}")"
  same "the settings are those of before" "updates: true" "$(head -1 /etc/netdata-manager/config.yaml)"
  updates_are on
  check "nothing is in /opt" test ! -e /opt/netdata

  first=$(manager_pid)
  with 0 kickstart "${claim[@]}" two
  check "it finds the installation" grep "Found an existing netdata install at /, with installation type 'kickstart-static'" /tmp/log
  claimed_with two
  same "the same nd-manager goes on" "${first}" "$(manager_pid)"

  publish newer
  echo "NETDATA_ARTIFACT_URL_PREFIX=${NETDATA_ARTIFACT_URL_PREFIX}" > /etc/netdata/netdata-updater.conf
  pkill -f '^/nd-manager serve'
  setsid /nd-manager serve "${registry}" stable=p301 nightly=p301 v3.0.1=p301 < /dev/null > /tmp/registry.log 2>&1 &
  with 0 kickstart
  installed_right 3.0.1
  within 20 is_new_service
  within 30 release_answers
  report "the Agent answers" $?
  claimed_with two
  same "the Agent is the newest one" v3.0.1 "$(nd-manager status --json | tr -d ' \n' | sed 's/.*"active":{[^}]*"version":"\([^"]*\)".*/\1/')"

  # What the script did always, also when it has worked.
  with 1 kickstart --claim-only "${claim[@]}" three
  claimed_with three

  service stop > /tmp/out 2>&1
  with 0 kickstart
  sleep 3
  same "a stopped service stays stopped" "" "$(all_running | grep -v runsv)"
  service start > /tmp/out 2>&1
  within 90 release_answers

  # The archive of an earlier version, which has an Agent.
  printf '#!/bin/sh\n[ "$1" != --list ] || { echo ./netdata-installer.sh; exit; }\ntouch /tmp/ran\n' > "/mirror/netdata-$(uname -m)-latest.gz.run"
  sign_list
  snapshot > /tmp/snapshot
  with 1 kickstart --static-only --reinstall
  check "it says why" grep "which cannot replace it" /tmp/log
  check "nothing of it ran" test ! -e /tmp/ran
  nothing_changed "nothing was changed"

  cp "${list}" /tmp/list
  with 0 kickstart --uninstall
  same "nothing runs" "" "$(all_running | grep -v runsv)"
  removed
  same "no state, settings or accounts are left" "" "$(ls -d /etc/netdata /etc/netdata-manager /var/{lib,cache,log}/netdata 2> /dev/null; grep '^netdata' /etc/passwd /etc/group)"
}
# Without updates, the release is that of the archive, and a newer one waits.
# Nothing but the prepared directory can be reached.
case_kickstart-offline() { # booted systemd other
  can_kickstart
  local arch prefix=http://127.0.0.1:8099
  arch=$(uname -m)
  publish new
  add_releases p300
  NETDATA_ARTIFACT_URL_PREFIX=${prefix} with 0 kickstart --prepare-offline-install-source /media/first --offline-architecture "${arch}"
  same "what it prepared" "Manifest Version channel install.sh kickstart.sh netdata-${arch}-latest.gz.run netdata-release-${arch}-latest.tar sha256sums.txt" \
    "$(cd /media/first && echo Manifest Version channel install.sh kickstart.sh netdata-[!r]* netdata-r* sha256sums.txt)"
  same "... and nothing else" 8 "$(ls /media/first | wc -l)"
  publish newer
  add_releases p301
  NETDATA_ARTIFACT_URL_PREFIX=${prefix} with 0 kickstart --prepare-offline-install-source /media/all
  check "without an option, it has all processors" test -e /media/all/netdata-release-other-latest.tar
  pkill -f '^/nd-manager files'

  # As a copy that ended too early.
  cp -r /media/first /media/cut
  truncate -s 1000 "/media/cut/netdata-release-${arch}-latest.tar"
  with 1 sh /media/cut/install.sh --non-interactive --disable-telemetry
  check "it notices a file that is cut" grep "Invalid file size for" /tmp/log
  check "nothing was installed" test ! -e /usr/sbin/nd-manager
  rm "/media/cut/netdata-release-${arch}-latest.tar"
  with 1 sh /media/cut/install.sh --non-interactive --disable-telemetry
  check "it notices a file that is missing" grep "is missing in /media/cut" /tmp/log
  check "nothing was installed" test ! -e /usr/sbin/nd-manager

  with 0 sh /media/first/install.sh --non-interactive --disable-telemetry
  answers_now
  installed_right 3.0.0
  updates_are off
  same "the settings" "updates: package" "$(cat /etc/netdata-manager/config.yaml)"

  with 0 sh /media/all/install.sh --non-interactive
  answers_now
  installed_right 3.0.1
  same "the Agent is the new one" v3.0.1 "$(nd-manager status --json | tr -d ' \n' | sed 's/.*"active":{[^}]*"version":"\([^"]*\)".*/\1/')"

  service stop > /tmp/out 2>&1
  with 0 sh /media/all/install.sh --non-interactive
  sleep 3
  same "a stopped service stays stopped" "" "$(all_running | grep -v runsv)"
}
# Whoever made the directory can also write its list. The signature is another matter.
case_kickstart-offline-foreign() { # booted systemd other
  can_kickstart
  local file
  publish new
  add_releases p300
  file=/mirror/netdata-release-$(uname -m)-latest.tar
  mkdir /tmp/layout
  tar -x -f "${file}" -C /tmp/layout
  # The document is the only file with this text in it.
  grep -l '"type": "netdata-release"' /tmp/layout/blobs/sha256/* > /tmp/document
  sed 's/"description": "/&x/' "$(cat /tmp/document)" > /tmp/changed
  cat /tmp/changed > "$(cat /tmp/document)"
  tar -c -f "${file}" -C /tmp/layout oci-layout index.json blobs
  sign_list
  echo stable > /mirror/channel
  with 1 kickstart --static-only --offline-install-source /mirror
  check "it says why" grep "cannot install the Netdata Agent from /.*mirror/netdata-release" /tmp/log
  check "nothing runs from it" test ! -e "${state}/store/current"
}
case_kickstart-pinned() { # booted systemd other
  can_kickstart
  mirror
  connect &
  with 0 kickstart --static-only --offline-install-source /mirror
  wait $!
  answers_now
  installed_right 3.0.0
  same "the settings" "updates: package" "$(head -1 /etc/netdata-manager/config.yaml)"
  same "who can change them" "644 root:root" "$(stat -c '%a %U:%G' /etc/netdata-manager/config.yaml)"
  updates_are off
  # Those of the administrator stay.
  sed -i '1s/.*/updates: true/' /etc/netdata-manager/config.yaml
  with 0 kickstart --static-only --reinstall --offline-install-source /mirror
  check "it says that they stay" grep 'Not changing /etc/netdata-manager/config.yaml' /tmp/log
  same "the settings stay" "updates: true" "$(head -1 /etc/netdata-manager/config.yaml)"
  answers_now
}
case_kickstart-fails() { # booted systemd other
  can_kickstart
  mirror
  # Of another package manager.
  chmod o+w /etc/logrotate.d 2> /dev/null || mkdir -m 0757 /etc/logrotate.d
  with 1 kickstart --install-type any --offline-install-source /mirror
  check "it says why" grep 'users other than root can change /etc/logrotate.d' /tmp/log
  check "it does not try to build the Agent" grep 'cannot be installed on this system' /tmp/log
  same "the settings are gone again" "" "$(ls -d /etc/netdata-manager 2> /dev/null)"
  chmod o-w /etc/logrotate.d

  # Without the registry of the tests there is no release.
  with 1 kickstart --static-only --offline-install-source /mirror --claim-token one --claim-rooms a-room
  check "it says why" grep 'there is no Netdata Agent that runs yet' /tmp/log
  check "with what nd-manager says" grep '^Active  *nothing is installed' /tmp/log
  installed_right 3.0.0
  claimed_with one
  connect
  service restart > /tmp/out 2>&1
  works
}
break_service() {
  case ${init} in
    systemd)
      mkdir -p /etc/systemd/system/netdata.service.d
      printf '[Service]\nExecStartPre=/bin/false\n' > /etc/systemd/system/netdata.service.d/broken.conf
      systemctl daemon-reload
      ;;
    openrc) echo 'rc_need="missing"' >> /etc/conf.d/netdata ;;
    *) not_tested "no way to break the service before it is there" ;;
  esac
}
case_kickstart-no-build() { # booted systemd other
  can_kickstart
  mirror
  # A release to build from source, which would replace the files of nd-manager.
  mkdir -p /tmp/source/netdata-v3.0.0
  printf '#!/bin/sh\ntouch /tmp/built\n' > /tmp/source/netdata-v3.0.0/netdata-installer.sh
  chmod +x /tmp/source/netdata-v3.0.0/netdata-installer.sh
  tar -C /tmp/source -czf /mirror/netdata-v3.0.0.tar.gz netdata-v3.0.0
  (cd /mirror && echo "netdata-v3.0.0.tar.gz $(wc -c < netdata-v3.0.0.tar.gz) $(sha256sum < netdata-v3.0.0.tar.gz | cut -d ' ' -f 1)" >> Manifest)
  break_service
  with 1 kickstart --install-type any --offline-install-source /mirror
  check "it says why" grep "The installation of nd-manager is not complete" /tmp/log
  check "it does not build the Agent" test ! -e /tmp/built
  check "nor says that it will" fails grep "falling back to alternative" /tmp/log
  check "nd-manager stays" test -x /usr/sbin/nd-manager
}
case_kickstart-new-claim() { # booted systemd other
  can_kickstart
  static_service
  printf '[global]\n    url = https://app.netdata.cloud\n    token = old\n' > /opt/netdata/etc/netdata/claim.conf
  printf "INSTALL_TYPE='kickstart-static'\nPREBUILT_ARCH='x86_64'\n" > /opt/netdata/etc/netdata/.install-type
  # The Agent that still runs gets it too.
  printf '#!/bin/sh\necho "$*" >> /tmp/told\n' > /opt/netdata/bin/netdatacli
  chmod +x /opt/netdata/bin/netdatacli
  mirror
  connect_later &
  with 0 kickstart --reinstall --offline-install-source /mirror --claim-token new --claim-rooms a-room
  within 120 test ! -e "${before}"
  report "the migration ends" $?
  claimed_with new
  same "the Agent of before knows it" reload-claiming-state "$(cat /tmp/told)"
  same "it has room and address" 2 "$(grep -c 'rooms = a-room\|url = https' /etc/netdata/claim.conf)"
}
case_kickstart-uninstall-refused() { # booted systemd other
  can_kickstart
  static_service
  # As with a DEM runtime that is in use.
  printf '#!/bin/sh\nexit 3\n' > /opt/netdata/usr/libexec/netdata/netdata-uninstaller.sh
  chmod +x /opt/netdata/usr/libexec/netdata/netdata-uninstaller.sh
  with 0 run_archive new
  within 20 static_alive
  with 1 kickstart --uninstall
  check "the Agent that is left has its user" grep -q '^netdata:' /etc/passwd
  check "and its files" test -x /opt/netdata/bin/netdata
}
case_kickstart-stopped() { # booted systemd other
  can_kickstart
  mirror
  with 0 kickstart --static-only --dont-start-it --offline-install-source /mirror
  same "nothing runs" "" "$(all_running | grep -v runsv)"
  # Without a service manager, or with a service that nobody may start.
  [ ${init} = systemd ] || return 0
  systemctl mask netdata.service 2> /dev/null
  with 1 kickstart --static-only --reinstall --offline-install-source /mirror
  check "it says why" grep 'its service does not run' /tmp/log
}
# Before the state of a static installation is copied.
case_kickstart-uninstall-early() { # booted systemd other
  can_kickstart
  static_service
  printf '#!/bin/sh\necho "$*" > /tmp/static-uninstaller\n' > /opt/netdata/usr/libexec/netdata/netdata-uninstaller.sh
  chmod +x /opt/netdata/usr/libexec/netdata/netdata-uninstaller.sh
  with 0 run_archive new
  with 0 kickstart --uninstall
  check "nd-manager is gone" test ! -e /usr/sbin/nd-manager
  same "the uninstaller of the static installation ran too" "--yes --env /opt/netdata/etc/netdata/.environment --force" "$(cat /tmp/static-uninstaller)"
}

# Before its state is copied, the removal returns to the static installation.
case_static-back() { # booted systemd other
  local job rotated
  static_service
  rotated=$(cat /etc/logrotate.d/netdata)
  with 0 run_archive new
  within 20 static_alive
  remove_it
  same "its logs are rotated" "${rotated}" "$(cat /etc/logrotate.d/netdata)"
  same "nothing of the archive is left" "" "$(ls -d /usr/sbin/nd-manager "${share}" "${state}" 2> /dev/null)"
  within 20 static_alive
  report "the static Agent runs" $?
  same "alone" "" "$(all_running | grep -v 'runsv\|/opt/netdata/')"
  if [ ${init} != none ]; then
    check "its service is that of before" service status
    check "it starts with the system" starts_with_system
    service restart > /dev/null 2>&1
    within 20 static_alive
    report "the service can restart it" $?
  fi
  job=$(find /etc/cron.daily /etc/periodic/daily -name 'netdata-updater*' 2> /dev/null | head -1)
  same "the daily job is that of before" /opt/netdata/usr/libexec/netdata/netdata-updater.sh "$(readlink -f "${job}")"
}

# ---------------------------------------------------------------------------------------------------------------------
# Interruptions

# Counts the commands of install.sh, and kills it before the one with the number in /tmp/kill-at.
count_commands() {
  local name real
  rm -rf /tmp/steps
  mkdir -p /tmp/steps
  for name in awk cat chmod chown cp cut flock grep head id ln ls mkdir mv readlink rm rmdir sed sha256sum sort stat sync tail touch \
    systemctl systemd-sysusers systemd-tmpfiles useradd groupadd usermod adduser addgroup getent rc-service rc-update sv setsid du; do
    real=$(command -v "${name}") || continue
    cat > "/tmp/steps/${name}" << END
#!/bin/sh
PATH=${PATH}
if [ -e /tmp/session ]; then
  # Commands of a pipe run at the same time.
  until mkdir /tmp/counting 2> /dev/null; do :; done
  read -r n < /tmp/count
  n=\$((n + 1))
  echo \$n > /tmp/count
  if [ "\$n" = "\$(cat /tmp/kill-at)" ]; then
    echo "\$n: ${name} \$*" >> /tmp/killed
    read -r session < /tmp/session
    mv /tmp/session /tmp/session.done
    rmdir /tmp/counting
    kill -9 -"\$session"
    exit 1
  fi
  rmdir /tmp/counting
fi
exec ${real} "\$@"
END
    chmod +x "/tmp/steps/${name}"
  done
}
# Whether it was killed.
kill_at() { # NUMBER COMMAND...
  echo "$1" > /tmp/kill-at
  echo 0 > /tmp/count
  rm -f /tmp/session /tmp/session.done
  rm -rf /tmp/counting
  shift
  # Not 'PATH=... setsid', which would find the setsid in there, and that one restores PATH.
  setsid env "PATH=/tmp/steps:${PATH}" sh -c 'echo $$ > /tmp/session; exec "$@"' sh "$@" > /tmp/log 2>&1 < /dev/null
  [ -e /tmp/session.done ] || { rm -f /tmp/session; return 1; }
}
unpack() { # new | newer DIRECTORY
  local archive skip
  archive=$(ls /packages/"$1"/*.gz.run)
  skip=$(grep -a -m 1 '^skip=' "${archive}" | cut -d '"' -f 2)
  mkdir -p "$2"
  tail -n +$((skip + 1)) "${archive}" | tar -xz -C "$2"
}

# At each step, the static Agent goes on or can be started, and another run completes the work.
case_killed-static() { # booted systemd other
  local n old bad=0 runs=0
  static_service
  unpack new /tmp/unpacked
  count_commands
  for n in $(seq 1 "${STRIDE:-3}" 2000); do
    old=$(static_pid)
    [ ${init} != systemd ] || systemctl reset-failed
    if ! kill_at "${n}" sh /tmp/unpacked/tree/usr/share/netdata-manager/install.sh; then
      echo "it has $(cat /tmp/count) commands"
      break
    fi
    runs=$((runs + 1))
    step=$(tail -1 /tmp/killed)
    case ${init} in
      # The Agent must be there without any help.
      systemd | openrc | none) [ "$(static_pid)" = "${old}" ] || { report "killed at ${step}: the static Agent goes on" 1 "${old} -> $(static_pid)"; bad=1; } ;;
      *) within 15 static_alive || { report "killed at ${step}: the static Agent runs" 1; bad=1; } ;;
    esac
    # As the next start of the system would do.
    if [ $((n % 5)) -eq 0 ] && [ ${init} != none ]; then
      service restart > /tmp/out 2>&1
      if [ ${init} = openrc ]; then pkill -f "${static_agent}"; rc-service netdata restart > /tmp/out 2>&1; fi
      within 20 static_alive || { report "killed at ${step}: the service starts the static Agent" 1 "$(tail -3 /tmp/out)"; bad=1; }
    fi
    # In every second round, the next one is interrupted too.
    [ $((n % 2)) -eq 0 ] || kill_at $((n + 7)) sh /tmp/unpacked/tree/usr/share/netdata-manager/install.sh
    sh /tmp/unpacked/tree/usr/share/netdata-manager/install.sh > /tmp/log 2>&1 || { report "killed at ${step}: the next run" 1 "$(tail -2 /tmp/log)"; bad=1; }
    failed_before=${failed}
    installed_right 3.0.0 > /tmp/right
    [ "${failed}" = "${failed_before}" ] || { echo "after ${step}:"; grep FAIL /tmp/right; bad=1; }
    grep -qx 'static /opt/netdata' "${before}" || { report "killed at ${step}: the static installation is known" 1 "$(cat "${before}")"; bad=1; }
    within 15 static_alive || { report "killed at ${step}: the static Agent runs in the end" 1; bad=1; }
    within 15 is_new_service_or_unit || { report "killed at ${step}: nd-manager works in the end" 1; bad=1; }
    # Back to the static installation, by way of a removal that is interrupted too.
    kill_at $((n * 2 + 1)) sh "${share}/install.sh" --remove
    [ ! -e "${share}/install.sh" ] || sh "${share}/install.sh" --remove > /tmp/log 2>&1
    [ ! -e "${share}" ] && [ ! -e "${state}" ] && [ ! -e /usr/sbin/nd-manager ] || { report "killed at ${step}: the removal" 1 "$(find "${share}" "${state}" /usr/sbin/nd-manager 2> /dev/null; cat /tmp/log)"; bad=1; }
    if ! within 15 static_alive; then
      [ ${init} != none ] || { start_static_alone; continue; }
      service start > /tmp/out 2>&1
      within 15 static_alive || { report "killed at ${step}: back to the static Agent" 1 "$(tail -2 /tmp/out)"; bad=1; break; }
    fi
  done
  check "commands were interrupted" test "${runs}" -gt 10
  report "all ${runs} interruptions leave a system that works" "${bad}"
}

# From one version to the next. The service of before goes on.
case_killed-update() { # booted systemd other
  local n bad=0 runs=0 first
  sources
  unpack new /tmp/unpacked
  unpack newer /tmp/unpacked-newer
  count_commands
  sh /tmp/unpacked/tree/usr/share/netdata-manager/install.sh > /tmp/log 2>&1
  report "the first installation" $?
  works
  for n in $(seq 1 "${STRIDE:-3}" 2000); do
    first=$(manager_pid)
    if ! kill_at "${n}" sh /tmp/unpacked-newer/tree/usr/share/netdata-manager/install.sh; then
      echo "it has $(cat /tmp/count) commands"
      break
    fi
    runs=$((runs + 1))
    step=$(tail -1 /tmp/killed)
    within 20 is_new_service || { report "killed at ${step}: a service runs" 1; bad=1; }
    sh /tmp/unpacked-newer/tree/usr/share/netdata-manager/install.sh > /tmp/log 2>&1 || { report "killed at ${step}: the next run" 1 "$(tail -2 /tmp/log)"; bad=1; }
    failed_before=${failed}
    installed_right 3.0.1 > /tmp/right
    [ "${failed}" = "${failed_before}" ] || { echo "after ${step}:"; grep FAIL /tmp/right; bad=1; }
    within 20 is_new_service || { report "killed at ${step}: the service runs in the end" 1; bad=1; }
    # An interruption must not hide that the service still has the old program.
    [ "$(manager_pid)" != "${first}" ] || { report "killed at ${step}: the service has the new program" 1; bad=1; }
    # To the version before, which install.sh does not do.
    sed 's/^version .*/version v2.99.0/' "${list}" > /tmp/list && cp /tmp/list "${list}"
    # It allows five starts in ten seconds.
    [ ${init} != systemd ] || systemctl reset-failed
    sh /tmp/unpacked/tree/usr/share/netdata-manager/install.sh > /tmp/log 2>&1
  done
  check "commands were interrupted" test "${runs}" -gt 10
  report "all ${runs} interruptions leave a system that works" "${bad}"
  works
}

# A file system with too little space, at each place.
case_disk-full() { # booted systemd other
  local old size
  static_service
  old=$(static_pid)
  mkdir -p "${share}" /usr/libexec/netdata "${state}"
  for place in "${share}" /usr/libexec/netdata; do
    for size in 4k 20k 36k; do
      mount -t tmpfs -o "size=${size},mode=755" none "${place}"
      run_archive new > /tmp/log 2>&1
      if [ -e /usr/sbin/nd-manager ]; then
        echo "${size} are enough for ${place}"
        remove_it > /tmp/out
        check "the removal" fails grep FAIL /tmp/out
        umount "${place}"
        within 15 static_alive
        mkdir -p "${place}"
        break
      fi
      check "${place} with ${size}: it says so" grep -i 'disk full' /tmp/log
      umount "${place}"
      same "nothing is left behind" "" "$(no_leftovers)"
      check "and nothing was replaced" fails test -e /usr/sbin/nd-manager
      check "the static Agent goes on" static_alive
    done
  done
  # Not every file system tells that a copy is incomplete.
  unpack new /tmp/unpacked
  mkdir -p /tmp/short
  printf '#!/bin/sh\nhead -c 100 "$1" > "$2"\n' > /tmp/short/cp
  chmod +x /tmp/short/cp
  with 1 env "PATH=/tmp/short:${PATH}" sh /tmp/unpacked/tree/usr/share/netdata-manager/install.sh
  check "and nothing was replaced" fails test -e /usr/sbin/nd-manager
  same "nothing is left behind" "" "$(no_leftovers)"
  printf '#!/bin/sh\nkill -TERM "$PPID"\nexec %s "$@"\n' "$(command -v cp)" > /tmp/short/cp
  with 1 env "PATH=/tmp/short:${PATH}" sh /tmp/unpacked/tree/usr/share/netdata-manager/install.sh
  same "nor by a signal" "" "$(no_leftovers)"
  # Nobody may forget that there is something to take over.
  mkdir -p "${state}"
  mount -t tmpfs -o size=4k,nr_inodes=1,mode=755 none "${state}"
  with 1 run_archive new
  check "it stops before nd-manager is there" fails test -e /usr/sbin/nd-manager
  umount "${state}"
  with 0 run_archive new
  installed_right 3.0.0
  same "what the migration finds" "static /opt/netdata" "$(grep -v '^#' "${before}")"
  static_moves
}

# In a system that somebody else uses at the same time.
case_twice() { # booted systemd other
  unpack new /tmp/unpacked
  sources
  local n pids=()
  for n in 1 2 3; do
    sh /tmp/unpacked/tree/usr/share/netdata-manager/install.sh > "/tmp/log.${n}" 2>&1 &
    pids+=($!)
  done
  local good=0
  for n in "${pids[@]}"; do ! wait "${n}" || good=$((good + 1)); done
  check "one of them has installed it" test ${good} -ge 1
  check "the others say why not" grep -l 'another process installs' /tmp/log.1 /tmp/log.2 /tmp/log.3
  installed_right 3.0.0
  works
  with 0 run_archive new
}

# nd-manager is started again after it was killed.
case_crash() { # booted systemd other
  local first
  [ ${init} != none ] || not_tested "nothing watches it here"
  sources
  with 0 run_archive new
  works
  first=$(manager_pid)
  kill -9 "${first}"
  within 60 is_new_service
  report "nd-manager runs again" $? "${first} -> $(manager_pid)"
  works
}

case_masked() { # booted systemd
  systemctl mask netdata.service 2> /dev/null
  with 0 run_archive new
  same "a masked service stays so" masked "$(enabled)"
  same "nothing runs" "" "$(all_running)"
}
# Nobody asked for it, and the updater gives --dont-start-it then.
case_static-disabled() { # booted systemd
  static_service
  systemctl disable netdata.service 2> /dev/null
  with 0 run_archive new
  connect
  within 100 migrated
  report "the migration ends" $?
  works
  same "it does not start with the system" disabled "$(enabled)"
}
# Without a package: its files are replaced.
# Not taken over. It would use the files and the port of the new one.
case_source-other() { # booted other
  local old
  [ ${init} = openrc ] || not_tested "the others stop what the service of before has started"
  mkdir -p /run/netdata /var/lib/netdata/registry
  echo source-id > /var/lib/netdata/registry/netdata.public.unique.id
  cp "$(command -v bash)" /usr/sbin/netdata
  mkfifo /tmp/never
  cat > /etc/init.d/netdata << 'END'
#!/sbin/openrc-run
command=/usr/sbin/netdata
command_args="-c 'read -r _ <> /tmp/never'"
command_background=yes
pidfile=/run/netdata/netdata.pid
END
  chmod +x /etc/init.d/netdata
  rc-service netdata start
  within 10 pgrep -f '^/usr/sbin/netdata -c'
  old=$(pgrep -f '^/usr/sbin/netdata -c')
  check "the Agent from source runs" test -n "${old}"
  sources
  with 0 run_archive new
  works
  same "the Agent from source has ended" "" "$(pgrep -f '^/usr/sbin/netdata -c')"
  same "its identity stays" source-id "$(cat /var/lib/netdata/registry/netdata.public.unique.id)"
}
case_source() { # booted systemd
  cp "$(command -v sleep)" /usr/sbin/netdata
  printf '[Service]\nExecStart=/usr/sbin/netdata 100000\n[Install]\nWantedBy=multi-user.target\n' > /usr/lib/systemd/system/netdata.service
  systemctl daemon-reload
  systemctl enable --now netdata.service 2> /dev/null
  local old
  old=$(pid)
  with 0 run_archive new
  same "the old Agent goes on" "${old} active" "$(pid) $(property ActiveState)"
  systemctl restart netdata.service > /dev/null 2>&1
  same "and a restart does not end it" "${old} active" "$(pid) $(property ActiveState)"
  connect
  within 100 migrated
  report "the migration ends" $?
  works
  same "the old Agent is gone" "" "$(pgrep -f 'netdata 100000')"
}

# The environment says it to all other cases.
case_telemetry() { # nothing systemd other
  local opt_out=/etc/netdata/.opt-out-from-anonymous-statistics
  (unset DISABLE_TELEMETRY && with 0 run_archive new --dont-start-it) | tee /tmp/out
  check "that works" fails grep -q '^FAIL' /tmp/out
  # Where a service that is enabled also runs, it is not.
  case ${init} in
    runit | dinit) check "it says how to enable the service" grep 'start it now and with the system' /tmp/log ;;
  esac
  check "statistics are as the Agent has them" test ! -e "${opt_out}"
  with 0 run_archive new --dont-start-it
  check "DISABLE_TELEMETRY is heard later too" test -e "${opt_out}"
  rm "${opt_out}"
  unset DISABLE_TELEMETRY
  with 0 run_archive new --dont-start-it --disable-telemetry
  check "and so is the option" test -e "${opt_out}"
}

# The order of nd-release: see version.rs.
case_versions() { # nothing systemd other
  local text=/packages/new older=
  unpack new /tmp/unpacked
  eval "$(sed -n '/^key() {/,/^}/p; /^is_newer() {/,/^}/p' /tmp/unpacked/tree/usr/share/netdata-manager/install.sh)"
  for text in v2.9.9 v2.13.0 v2.13.1 v2.13.0-1-nightly v2.13.0-99-nightly v2.13.0-724-nightly v2.13.1-3-nightly v2.14.0 v2.14.0-1-nightly v3.0.0 v10.0.0; do
    # shellcheck disable=SC2015
    [ -z "${older}" ] || { is_newer "${text}" "${older}" && ! is_newer "${older}" "${text}" && ! is_newer "${text}" "${text}"; }
    report "${text} is newer than ${older:-nothing}" $?
    older=${text}
  done
}

# ---------------------------------------------------------------------------------------------------------------------
# With the real Agent

real_answers() { # WHEN
  within 120 release_answers
  report "$1: the release answers" $? "$(nd-manager status | head -3 | tr '\n' ' ')"
  within 30 agent_answers
  report "$1: the Agent answers" $? "$(netdata -V 2>&1 | head -1)"
  same "$1: it is from the store" 0 "$(pgrep -x netdata | while read -r p; do readlink "/proc/${p}/exe"; done | grep -vc "^${state}/store/releases/")"
  same "$1: its user" netdata "$(stat -c %U "/proc/$(pgrep -x netdata | head -1)")"
  check "$1: the plugins run" pgrep -f 'apps.plugin|go.d.plugin'
  same "$1: no eBPF" "" "$(pgrep -f ebpf)"
}
no_ebpf() {
  mkdir -p /etc/netdata
  printf '[plugins]\n    ebpf = no\n    ebpf-go = no\n' > /etc/netdata/netdata.conf
}
case_real-fresh() { # booted real
  if [ ! -e /var/tmp/restarted ]; then
    no_ebpf
    sources
    with 0 run_archive new "${updater_options[@]}" --disable-telemetry
    real_answers now
    check "netdatacli" netdatacli ping
    check "'netdata -V' works as root" netdata -V
    no_privileged_files
    service_log | tail -5
    restart_system
    return
  fi
  real_answers "after a restart of the system"
  service stop > /tmp/out 2>&1
  report "the service stops" $? "$(tail -1 /tmp/out)"
  same "nothing runs" "" "$(all_running)"
  service start > /tmp/out 2>&1
  real_answers "after stop and start"
  remove_it
  same "nothing runs" "" "$(all_running)"
  removed
}
installed_static_real() {
  static_service
  within 60 agent_answers
}
real_moved() {
  within 300 test ! -e "${before}"
  report "the migration ends" $? "$(service_log | grep -v '^{' | tail -1)"
  real_answers "after the migration"
  same "the identity" "$1" "$(cat /var/lib/netdata/registry/netdata.public.unique.id) $(agent_id)"
  history_is_there
  same "no old Agent is left" "" "$(static_pid)"
  updates_are on
  no_privileged_files
}
if [ ${init} != systemd ]; then
  history_is_there() {
    local points moved
    moved=$(stat -c %Y /opt/netdata/.moved-to-nd-manager)
    curl -s "http://localhost:19999/api/v1/data?chart=system.cpu&after=-600&points=600&format=csv&options=seconds" > /tmp/history
    # Without the last seconds, in which the new Agent may have begun.
    points=$(awk -F , -v change="$((moved - 5))" 'NR > 1 && $1 + 0 < change { for (i = 2; i <= NF; i++) if ($i + 0 > 0) { n++; break } } END { print n + 0 }' /tmp/history)
    [ "${points}" -ge 10 ]
    report "metrics from before the change" $? "${points} seconds"
  }
fi
case_real-static() { # booted real
  local id
  if [ ! -e /var/tmp/restarted ]; then
    installed_static_real
    id=$(static_id)
    echo "${id}" > /var/tmp/id
    with 0 run_archive new "${updater_options[@]}"
    within 60 agent_answers
    report "the static Agent answers" $? "$(static_pid)"
    connect
    real_moved "${id} ${id}"
    restart_system
    return
  fi
  id=$(cat /var/tmp/id)
  real_answers "after a restart of the system"
  same "the identity" "${id}" "$(agent_id)"
  remove_it
  same "nothing runs" "" "$(all_running)"
}
# The updater of the static installation itself finds the archive, gets it and runs it.
case_real-updater() { # booted real
  local id
  installed_static_real
  id=$(static_id)
  mirror
  cat /mirror/Manifest
  # The version of the archive is not published anywhere.
  export NETDATA_ARTIFACT_URL_PREFIX=file:///mirror NETDATA_FORCE_UPDATE=1 NETDATA_ACCEPT_MAJOR_VERSIONS="1 2 3"
  with 0 /opt/netdata/usr/libexec/netdata/netdata-updater.sh --not-running-from-cron --no-updater-self-update
  installed_right 3.0.0
  within 60 agent_answers
  report "the static Agent answers" $?
  connect
  real_moved "${id} ${id}"
}

# An existing 2.13.1, with today's command to install and claim.
# The updater of the static installation reads the directory too.
case_real-kickstart-offline() { # booted real
  local id prefix=http://127.0.0.1:8099
  installed_static_real
  id=$(static_id)
  publish new
  add_releases p300
  NETDATA_ARTIFACT_URL_PREFIX=${prefix} with 0 kickstart --prepare-offline-install-source /media/all --offline-architecture "$(uname -m)"
  pkill -f '^/nd-manager files'
  patience=600
  NETDATA_ACCEPT_MAJOR_VERSIONS="1 2 3" with 0 sh /media/all/install.sh --non-interactive
  answers_now
  installed_right 3.0.0
  real_moved "${id} ${id}"
}
case_real-kickstart() { # booted real
  local id
  installed_static_real
  id=$(static_id)
  mirror
  export NETDATA_ARTIFACT_URL_PREFIX=file:///mirror NETDATA_FORCE_UPDATE=1 NETDATA_ACCEPT_MAJOR_VERSIONS="1 2 3"
  patience=600
  # The migration writes the settings.
  connect_later &
  with 0 kickstart --claim-token one --claim-rooms a-room
  wait
  answers_now
  installed_right 3.0.0
  claimed_with one
  real_moved "${id} ${id}"
  # The Agent itself writes log lines when the helper of DEM asks it for settings.
  allowed_output='comm=netdata'
  with 0 kickstart --uninstall
  same "nothing is left" "" "$(ls -d /opt/netdata /etc/netdata /etc/netdata-manager /var/{lib,cache,log}/netdata "${state}" /usr/sbin/nd-manager 2> /dev/null)"
}

# ---------------------------------------------------------------------------------------------------------------------

case "${1:-}" in
  # The systems of a case are those that its comment names. 'real' stands alone.
  list) cases | awk -v wanted="${3:-$2}" '{ for (i = 3; i <= NF; i++) if ($i == wanted) print $1 }' ;;
  needs)
    needs=$(cases | awk -v name="$2" '$1 == name { print $2 }')
    [ -n "${needs}" ] || { echo "there is no case '$2'" >&2; exit 1; }
    echo "${needs}"
    ;;
  run)
    declare -F "case_$2" > /dev/null || { echo "there is no case '$2'" >&2; exit 1; }
    echo "== $2 (${init})"
    if [ "$(cat /proc/1/comm)" = systemd ]; then
      within 60 test -S /run/systemd/private
      systemctl is-system-running --wait > /dev/null 2>&1
    elif [ ${init} = dinit ]; then
      within 20 test -S /run/dinitctl
    elif [ ${init} = none ] && [ "$(cat /proc/1/comm)" = init ]; then
      # OpenRC needs a moment.
      within 20 test -e /run/openrc/softlevel && init=openrc
      sleep 2
    fi
    prepare_manager
    "case_$2"
    if [ "${failed}" -ne 0 ]; then
      echo "-- the last output"
      tail -25 /tmp/log
      echo "-- the log of the service"
      service_log | tail -25
    fi
    echo "$2: ${failed} checks failed, ${SECONDS} s"
    exit $((failed > 0))
    ;;
  *)
    echo "usage: archive-checks.sh list systemd | other | real, needs CASE or run CASE" >&2
    exit 2
    ;;
esac
