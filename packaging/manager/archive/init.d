#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
#
# For the package and the archive. It needs no tool of a distribution, and also starts nd-manager where nothing manages
# services.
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
#
# chkconfig: 2345 99 01
# description: nd-manager, which runs and updates the Netdata Agent

PATH=/sbin:/usr/sbin:/bin:/usr/bin
program=/usr/sbin/nd-manager
pidfile=/run/netdata-manager.pid
agent_pidfile=/run/netdata/netdata.pid
# That of a static installation, whose init script this one replaces.
static_pidfile=/opt/netdata/var/run/netdata/netdata.pid
# Not in /var/log/netdata, where the Agent could put a link in its place.
log=/var/log/netdata-manager.log

[ -x "${program}" ] || exit 0

EXTRA_OPTS=
# shellcheck source=/dev/null
[ ! -r /etc/default/netdata ] || . /etc/default/netdata

# Prints the process of a pid file if it still has that name. Another one may have its number now.
process() { # PIDFILE NAME
  pid=
  name=
  state=
  threads=1
  # The user of the Agent could have put something there that never ends.
  [ -L "$1" ] || [ ! -f "$1" ] || read -r pid < "$1"
  case "${pid}" in '' | *[!0-9]*) return 1 ;; esac
  { read -r name < "/proc/${pid}/comm"; } 2> /dev/null
  [ "${name}" = "$2" ] || return 1
  # One that has ended keeps its name until its parent collects it, which the first process of some containers never does.
  # While other threads still write to a disk, it has not ended, although its first thread has.
  while read -r key value _; do
    case "${key}" in
      State:) state=${value} ;;
      Threads:) threads=${value} ;;
    esac
  done 2> /dev/null < "/proc/${pid}/status"
  { [ "${state}" != Z ] || [ "${threads}" -gt 1 ]; } && echo "${pid}"
}

running() { process "${pidfile}" nd-manager > /dev/null; }

# The Agent of an earlier installation, which had no nd-manager.
running_alone() { ! running && { process "${agent_pidfile}" netdata || process "${static_pidfile}" netdata; } > /dev/null; }

start() {
  # nd-manager waits for the Agent of a static installation, and takes it over. Any other would be in its way.
  running && return
  [ -n "$(process "${static_pidfile}" netdata)" ] || ! running_alone || return 0
  session=
  ! command -v setsid > /dev/null || session=setsid
  [ ! -L "${log}" ] || rm -f "${log}"
  # The shell becomes nd-manager, so the number is right whatever setsid does.
  # shellcheck disable=SC2016,SC2086
  ${session} sh -c 'echo $$ > "$0" && exec "$@"' "${pidfile}" \
    "${program}" run ${EXTRA_OPTS} -P "${agent_pidfile}" -D < /dev/null >> "${log}" 2>&1 &
  # Whether it can start at all shows at once.
  sleep 1
  running
}

end_process() { # PIDFILE NAME: it may need some time to save its database
  pid=$(process "$1" "$2") || return 0
  kill -TERM "${pid}" 2> /dev/null
  waited=0
  while [ "$(process "$1" "$2")" = "${pid}" ]; do
    [ ${waited} -ne 180 ] || kill -KILL "${pid}" 2> /dev/null
    [ ${waited} -lt 185 ] || return 1
    waited=$((waited + 1))
    sleep 1
  done
}

# In some shells, 'stop' and 'end' have a meaning already.
stop_all() {
  end_process "${pidfile}" nd-manager || return
  rm -f "${pidfile}"
  end_process "${agent_pidfile}" netdata && end_process "${static_pidfile}" netdata
}

tell() { # WHAT COMMAND
  printf '%s: ' "$1"
  shift
  if "$@"; then echo "done"; else echo "failed: see ${log}" && return 1; fi
}

case "$1" in
  start) tell "Starting Netdata" start ;;
  stop) tell "Stopping Netdata" stop_all ;;
  restart | force-reload) tell "Stopping Netdata" stop_all && tell "Starting Netdata" start ;;
  status)
    if running || running_alone; then
      echo "Netdata is running"
    else
      echo "Netdata is not running"
      exit 3
    fi
    ;;
  *)
    echo "usage: $0 {start|stop|restart|force-reload|status}" >&2
    exit 2
    ;;
esac
