#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
#
# The command 'netdata', until nd-manager answers to this name itself.

agent=/var/lib/netdata-manager/store/current/usr/sbin/netdata

case "${1:-}:${2:-}" in
  # These are settings for an Agent that runs.
  -W:set | -W:set2 | -W:debug_flags=* | -W:stacksize=*) ;;
  # These print something and end.
  -W:* | -v:* | -V:* | -h:* | --help:* | --version:*)
    if [ ! -x "${agent}" ]; then
      echo "No release of the Netdata Agent is installed yet: see 'nd-manager status'." >&2
      exit 1
    fi
    # The Agent never runs as root.
    if [ "$(id -u)" -eq 0 ]; then
      ! command -v runuser > /dev/null || exec runuser -u netdata -- "${agent}" "$@"
      # BusyBox has only this one.
      # shellcheck disable=SC2016
      exec su -s /bin/sh -c 'exec "$0" "$@"' -- netdata "${agent}" "$@"
    fi
    exec "${agent}" "$@"
    ;;
esac

case "${1:-}" in
  # Without nd-manager, the Agent would run without its privileged plugins, and nobody would notice.
  -*) exec /usr/sbin/nd-manager run "$@" ;;
  *) exec /usr/sbin/nd-manager "$@" ;;
esac
