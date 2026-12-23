#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
#
# The command 'netdata' in the image. Options are for the Agent, and commands for nd-manager.

agent=/opt/netdata-release/usr/sbin/netdata

# Whether the Agent prints something or does one task with these options, and ends.
ends() {
  while getopts :c:DdhP:i:p:s:t:u:vVW: option; do
    case "${option}" in
      h | v | V | '?' | :) return 0 ;;
      W)
        case "${OPTARG}" in
          set | set2 | stacksize=* | keepopenfds) ;;
          *) return 0 ;;
        esac
        ;;
      *) ;;
    esac
  done
  return 1
}

case "${1:-}" in
  -*)
    # As the entry point does it, with all that the plugins need.
    ends "$@" || exec /usr/sbin/run.sh "$@"
    # The Agent never runs as root.
    [ "$(id -u)" -ne 0 ] || exec runuser -u netdata -- "${agent}" "$@"
    exec "${agent}" "$@"
    ;;
  *) exec /usr/sbin/nd-manager "$@" ;;
esac
