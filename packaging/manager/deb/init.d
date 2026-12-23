#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
#
### BEGIN INIT INFO
# Provides:          netdata
# Required-Start:    $remote_fs
# Required-Stop:     $remote_fs
# Should-Start:      $network
# Should-Stop:       $network
# Default-Start:     2 3 4 5
# Default-Stop:      0 1 6
# Short-Description: Real-time charts for system monitoring
# Description:       nd-manager, which runs and updates the Netdata Agent
### END INIT INFO

PATH=/sbin:/usr/sbin:/bin:/usr/bin
program=/usr/sbin/nd-manager
pidfile=/run/netdata-manager.pid
agent_pidfile=/run/netdata/netdata.pid
# That of a static installation, whose init script this one replaces.
[ ! -e /opt/netdata/var/run/netdata/netdata.pid ] || static_pidfile=/opt/netdata/var/run/netdata/netdata.pid
# Not in /var/log/netdata, where the Agent could put a link in its place.
log=/var/log/netdata-manager.log

[ -x "${program}" ] || exit 0

. /lib/lsb/init-functions

EXTRA_OPTS=
[ ! -r /etc/default/netdata ] || . /etc/default/netdata

running() { start-stop-daemon --status --quiet --pidfile "${pidfile}" --name nd-manager; }

# The Agent of an earlier package, which had no nd-manager.
running_alone() {
  ! running || return 1
  for alone in "${agent_pidfile}" ${static_pidfile:-}; do
    ! start-stop-daemon --status --quiet --pidfile "${alone}" --name netdata || return 0
  done
  return 1
}

start() {
  log_daemon_msg "Starting Netdata" netdata
  # shellcheck disable=SC2086
  start-stop-daemon --start --quiet --oknodo --background --no-close --make-pidfile --pidfile "${pidfile}" \
    --name nd-manager --startas "${program}" -- run ${EXTRA_OPTS} -P "${agent_pidfile}" -D < /dev/null >> "${log}" 2>&1
  log_end_msg $?
}

stop() {
  log_daemon_msg "Stopping Netdata" netdata
  if running_alone; then
    start-stop-daemon --stop --quiet --retry TERM/180/KILL/5 --pidfile "${alone}" --name netdata
  else
    # It stops the Agent, which may need some time to save its database.
    start-stop-daemon --stop --quiet --oknodo --retry TERM/180/KILL/5 --remove-pidfile --pidfile "${pidfile}" \
      --name nd-manager
  fi
  log_end_msg $?
}

case "$1" in
  start) running_alone || start ;;
  stop) stop ;;
  restart | force-reload) stop && start ;;
  status)
    if running || running_alone; then
      log_success_msg "Netdata is running"
    else
      log_failure_msg "Netdata is not running"
      exit 3
    fi
    ;;
  *)
    echo "usage: /etc/init.d/netdata {start|stop|restart|force-reload|status}" >&2
    exit 2
    ;;
esac
