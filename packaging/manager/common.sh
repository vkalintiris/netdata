# This part is in the scripts of the DEB, the RPM and the archive.
#
# No script of a package asks anything, and none fails: a failure blocks apt for the whole system, and RPM ignores it. What
# has to succeed is done by 'nd-manager migrate', which can be repeated.

state=/var/lib/netdata-manager
# What was here before this package. As long as it exists, the change is not complete.
before=${state}/before
guards=/run/systemd/system/netdata.service.d
guard=${guards}/netdata-migrate.conf
# Written by 'nd-manager migrate'. The name may begin with more letters.
corrections=/etc/systemd/system/netdata.service.d
static=/opt/netdata
# Of a DEB that was removed, but not purged: the next one starts the service.
# shellcheck disable=SC2034
removed=/etc/netdata-manager/.removed
kept=/etc/systemd/system/netdata.service
# nd-manager looks for the first words of it.
kept_mark="# Kept by the package of nd-manager: the unit of ${static}, until nd-manager has its state."
rotation=/etc/logrotate.d/netdata

systemd_runs() { [ -z "${DPKG_ROOT:-}" ] && [ -d /run/systemd/system ]; }

# systemd before 230 does not know '--value'.
property() { # NAME UNIT
  systemctl show --property="$1" "$2" 2> /dev/null | sed "s/^$1=//"
}

runs() { # UNIT. A service that waits for its next start counts too
  systemd_runs || return 1
  case "$(property ActiveState "$1")" in
    active | activating | reloading) return 0 ;;
  esac
  return 1
}

# The user of the Agent could have put something there that never ends.
recorded_pid() { # FILE
  pid=
  if [ -f "$1" ] && [ ! -L "$1" ]; then read -r pid < "$1" || true; fi
  case "${pid}" in *[!0-9]*) ;; *) echo "${pid}" ;; esac
}

# Which installation is in use, 'static' or 'other': that of the program that runs as the service, or else the one that the
# unit or the init script names. Prints nothing if neither can tell.
used_installation() {
  pids=
  command=
  if systemd_runs; then
    pids=$(property MainPID netdata.service)
    command=$(property ExecStart netdata.service)
  else
    pids=$(recorded_pid /run/netdata/netdata.pid && recorded_pid "${static}/var/run/netdata/netdata.pid")
    command=$(grep -hv '^ *#' /etc/init.d/netdata /etc/sv/netdata/run /etc/runit/sv/netdata/run /etc/dinit.d/netdata 2> /dev/null)
  fi
  real=$(readlink -f "${static}")
  for pid in ${pids}; do
    # In a container without CAP_SYS_PTRACE, root cannot see what other users run, but the command line names it.
    runs_there=$(readlink "/proc/${pid}/exe" 2> /dev/null) ||
      runs_there=$({ tr '\0' '\n' < "/proc/${pid}/cmdline" | head -n 1; } 2> /dev/null)
    # The unit or the pid file can name a script that has started the Agent.
    case "${runs_there}" in
      "${static}"/* | "${real}"/*) echo static && return ;;
      */netdata | */netdata' (deleted)') echo other && return ;;
    esac
  done
  case "${command}" in
    *"${static}"/*) echo static ;;
    */netdata*) echo other ;;
  esac
}

# Before the files of earlier packages go: their names, one in a line with its version, are on the standard input. Fails if
# there is something to take over and this cannot be written down.
remember() {
  old=$(cat)
  # From here on there was a version of this package, so there is nothing to take over.
  [ ! -e /usr/sbin/nd-manager ] || return 0
  rm -f "${before}" "${guard}"
  found=
  if [ -x "${static}/bin/netdata" ]; then
    used=$(used_installation)
    # nd-manager makes this file when the state has moved out of there.
    if [ -z "${used}" ] && [ -z "${old}" ] && [ ! -e "${static}/.moved-to-nd-manager" ]; then used=static; fi
    [ "${used}" = static ] && found="static ${static}" || found="beside ${static}"
  fi
  [ -n "${old}" ] || is_static_found || runs netdata.service || return 0

  mkdir -p "${state}"
  chmod 0755 "${state}"
  {
    echo "# What this system had before the package of nd-manager" &&
      { [ -z "${old}" ] || echo "${old}"; } &&
      { [ -z "${found}" ] || echo "${found}"; }
  } > "${before}.new" && mv -f "${before}.new" "${before}" && return
  rm -f "${before}.new"
  return 1
}
is_static_found() { case "${found}" in static*) return 0 ;; esac; return 1; }

# Whether the Agent of a static installation is the one that runs, until its state is copied.
is_static() { grep -qs '^\(static\|copying\) ' "${before}"; }

starts_static() { # UNIT
  for unit_file in /etc/systemd/system /usr/lib/systemd/system /lib/systemd/system; do
    [ ! -f "${unit_file}/$1" ] || ! grep -q "^ExecStart=.*${static}/" "${unit_file}/$1" || return 0
  done
  return 1
}

is_kept() { [ ! -L "${kept}" ] && head -n 1 "${kept}" 2> /dev/null | grep -qxF "${kept_mark}"; }

# The Agent of a static installation goes on over crashes and restarts of the system until its state is copied, so its unit
# must still count when that of this package takes its place. A file or a link of the administrator there stays.
keep_unit() {
  # Then nd-manager was about to remove it. If that Agent has started again since, there is something new to copy.
  ! grep -qs '^copied ' "${before}" || return 0
  if ! is_static; then
    ! is_kept || drop_unit
    return
  fi
  [ ! -e "${kept}" ] && [ ! -L "${kept}" ] || is_kept || return 0
  for unit in /usr/lib/systemd/system/netdata.service /lib/systemd/system/netdata.service; do
    # After the first installation it is that of this package.
    grep -qs "^ExecStart=.*${static}/" "${unit}" || continue
    mkdir -p "${kept%/*}"
    # On the disk before the original goes, because systemd takes an empty unit for a masked one.
    # shellcheck disable=SC2015
    { echo "${kept_mark}" && cat "${unit}"; } > "${kept}.new" && sync && mv -f "${kept}.new" "${kept}" && sync ||
      rm -f "${kept}.new"
    break
  done
  ! systemd_runs || systemctl daemon-reload || true
}

# Where /lib is not /usr/lib, systemd looks there first, and static installations put their units there. They would count
# for ever.
drop_other_units() {
  other=/lib/systemd/system
  [ -d "${other}" ] && [ "$(readlink -f "${other}")" != "$(readlink -f /usr/lib/systemd/system)" ] || return 0
  # Until its state is copied, its Agent needs one.
  ! is_static || [ -e "${kept}" ] || [ -L "${kept}" ] || return 0
  for unit in netdata.service netdata-updater.service; do
    ! grep -qs "^ExecStart=.*${static}/" "${other}/${unit}" || rm -f "${other}/${unit}"
  done
  ! systemd_runs || systemctl daemon-reload || true
}

drop_unit() {
  rm -f "${kept}"
  ! systemd_runs || systemctl daemon-reload || true
}

# That of a static installation has its paths. No package owns it.
is_static_rotation() { [ -e "${before}" ] && grep -qs "${static}/" "${rotation}"; }

# Before the scripts of earlier packages can restart the service.
protect_agent() {
  [ -e "${before}" ] && ! is_static && runs netdata.service || return 0
  mkdir -p "${guards}"
  cat > "${guard}" << 'END'
# The Agent of the earlier installation still runs, although its files are gone. Until a release is installed there is
# nothing to replace it, so nobody may restart it, and it does not know the watchdog of the new unit.
# netdata-migrate.service deletes this file. To start nd-manager now: delete it, and run 'systemctl daemon-reload'.
[Unit]
RefuseManualStart=yes
[Service]
WatchdogSec=0
END
  systemctl daemon-reload
}

# Before nd-manager goes, while its files are still there. With a kept unit, the system is that of a static Agent again.
stop_service() { # COMMAND: stops units
  if ! is_kept; then
    "$@" netdata-migrate.service netdata.service || true
    return
  fi
  "$@" netdata-migrate.service || true
  # The migration may have stopped it for the copy.
  if ! runs netdata.service && grep -qs '"was_active": *true' /run/netdata-manager/migration.json; then
    systemctl start netdata.service || true
  fi
}

# The daily job was that of the static installation.
stop_updates() {
  kind=$(/usr/libexec/netdata/netdata-updater.sh --auto-update-status 2> /dev/null | sed -n 's/.* are on (\(.*\)).*/\1/p')
  /usr/libexec/netdata/netdata-updater.sh --disable-auto-updates > /dev/null || true
  if [ -n "${kind}" ] && { is_kept || is_static; }; then
    "${static}/usr/libexec/netdata/netdata-updater.sh" --enable-auto-updates > /dev/null 2>&1 || true
  fi
}

# Without nd-manager, none of this means anything, and an Agent of before could not run with it.
forget() {
  rm -f "${before}" "${before}.new" "${state}/unused-copy"
  for file in "${guard}" "${corrections}"/*zz-nd-manager.conf; do
    [ -e "${file}" ] || continue
    rm -f "${file}"
    rmdir "${file%/*}" 2> /dev/null || true
    ! systemd_runs || systemctl daemon-reload
  done
}

changing() { [ -e "${before}" ] || [ -e "${guard}" ]; }

has() { command -v "$1" > /dev/null 2>&1; }

account() { # passwd | group NAME: whether there is one
  if has getent; then getent "$1" "$2" > /dev/null; else grep -q "^$2:" "/etc/$1"; fi
}

# With the tools of shadow, or else those of BusyBox.
add_users() {
  if has systemd-sysusers; then
    systemd-sysusers /usr/lib/sysusers.d/netdata-manager.conf || true
  fi
  for user in netdata netdata-fetch; do
    home=/nonexistent
    [ "${user}" != netdata ] || home=/var/lib/netdata
    shell=/usr/sbin/nologin
    [ -x "${shell}" ] || shell=/sbin/nologin
    if ! account group "${user}"; then
      if has groupadd; then groupadd --system "${user}"; else addgroup -S "${user}"; fi || true
    fi
    account passwd "${user}" ||
      if has useradd; then
        useradd --system -g "${user}" --home-dir "${home}" --no-create-home --shell "${shell}" "${user}"
      else
        adduser -S -D -H -G "${user}" -h "${home}" -s "${shell}" "${user}"
      fi || true
  done

  # For the collectors that talk to these services.
  groups="docker ceph I2C"
  [ ! -d /etc/pve ] || groups="${groups} www-data"
  [ ! -e /dev/nvidiactl ] || groups="${groups} video"
  for group in ${groups} @EXTRA_GROUPS@; do
    ! account group "${group}" ||
      if has usermod; then usermod -a -G "${group}" netdata; else addgroup netdata "${group}"; fi || true
  done
}

start_change() { # Never waits
  # One that runs already is of the version before.
  systemctl restart netdata-migrate.service || true
  echo "netdata: the Agent that runs now goes on until its new release is installed."
  echo "netdata: to see how that goes: journalctl -u netdata-migrate"
}

# The releases are programs, and can be downloaded again. No package owns them, so nobody else would delete them.
delete_releases() {
  [ -d "${state}" ] || return 0
  size=$(du -sm "${state}" 2> /dev/null | cut -f 1)
  rm -rf "${state}"
  echo "netdata: deleted the downloaded releases (${size:-0} MB)"
}

# Lines are short, because dnf cuts them. Not deleted, because the Agent may still run from there.
report_releases() {
  [ -d "${state}/store" ] || return 0
  echo "netdata: this version does not need the downloaded releases ($(du -sm "${state}" | cut -f 1) MB)."
  echo "netdata: to delete them: rm -rf ${state}"
}
