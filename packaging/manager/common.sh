# This part is in the scripts of both the DEB and the RPM.
#
# No script asks anything, and none fails: a failure blocks apt for the whole system, and RPM ignores it. What has to
# succeed is done by 'nd-manager migrate', which can be repeated.

state=/var/lib/netdata-manager
# What was here before this package. As long as it exists, the change is not complete.
before=${state}/before
guards=/run/systemd/system/netdata.service.d
guard=${guards}/netdata-migrate.conf
# Written by 'nd-manager migrate'. The name may begin with more letters.
corrections=/etc/systemd/system/netdata.service.d
static=/opt/netdata
rotation=/etc/logrotate.d/netdata

systemd_runs() { [ -z "${DPKG_ROOT:-}" ] && [ -d /run/systemd/system ]; }

runs() { # UNIT. A service that waits for its next start counts too
  systemd_runs || return 1
  case "$(systemctl show --value --property=ActiveState "$1" 2> /dev/null)" in
    active | activating | reloading) return 0 ;;
  esac
  return 1
}

# Before the files of earlier packages go: their names, one in a line with its version, are on the standard input.
remember() {
  old=$(cat)
  # From here on there was a version of this package, so there is nothing to take over.
  [ ! -e /usr/sbin/nd-manager ] || return 0
  rm -f "${before}" "${guard}"
  found=
  if [ -x "${static}/bin/netdata" ] && [ ! -e /var/lib/netdata/registry/netdata.public.unique.id ]; then
    found="static ${static}"
  fi
  [ -n "${old}${found}" ] || runs netdata.service || return 0

  mkdir -p "${state}"
  chmod 0755 "${state}"
  {
    echo "# What this system had before the package of nd-manager" &&
      { [ -z "${old}" ] || echo "${old}"; } &&
      { [ -z "${found}" ] || echo "${found}"; }
  } > "${before}.new" && mv -f "${before}.new" "${before}" || rm -f "${before}.new"
}

# That of a static installation has its paths. No package owns it.
is_static_rotation() { [ -e "${before}" ] && grep -qs "${static}/" "${rotation}"; }

# Before the scripts of earlier packages can restart the service.
protect_agent() {
  [ -e "${before}" ] && runs netdata.service || return 0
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

# Without nd-manager, none of this means anything, and an Agent of before could not run with it.
forget() {
  rm -f "${before}" "${before}.new"
  for file in "${guard}" "${corrections}"/*zz-nd-manager.conf; do
    [ -e "${file}" ] || continue
    rm -f "${file}"
    rmdir "${file%/*}" 2> /dev/null || true
    ! systemd_runs || systemctl daemon-reload
  done
}

changing() { [ -e "${before}" ] || [ -e "${guard}" ]; }

add_users() {
  if command -v systemd-sysusers > /dev/null 2>&1; then
    systemd-sysusers /usr/lib/sysusers.d/netdata-manager.conf || true
  fi
  for user in netdata netdata-fetch; do
    home=/nonexistent
    [ "${user}" != netdata ] || home=/var/lib/netdata
    shell=/usr/sbin/nologin
    [ -x "${shell}" ] || shell=/sbin/nologin
    getent group "${user}" > /dev/null || groupadd --system "${user}" || true
    getent passwd "${user}" > /dev/null ||
      useradd --system -g "${user}" --home-dir "${home}" --no-create-home --shell "${shell}" "${user}" || true
  done

  # For the collectors that talk to these services.
  groups="docker ceph I2C"
  [ ! -d /etc/pve ] || groups="${groups} www-data"
  [ ! -e /dev/nvidiactl ] || groups="${groups} video"
  for group in ${groups} @EXTRA_GROUPS@; do
    ! getent group "${group}" > /dev/null || usermod -a -G "${group}" netdata || true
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
