#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
#
# The command 'netdata' in the image. Options are for the Agent, and commands for nd-manager.

agent=/opt/netdata-release/usr/sbin/netdata

case "${1:-}" in
  -*)
    # The Agent never runs as root.
    [ "$(id -u)" -ne 0 ] || exec runuser -u netdata -- "${agent}" "$@"
    exec "${agent}" "$@"
    ;;
  *) exec /usr/sbin/nd-manager "$@" ;;
esac
