#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
#
# ONLY FOR TESTS: takes the place of 'nd-manager migrate', which does not exist yet. It does what the package needs of
# it, and nothing for the user: no configuration is taken over, and without /real no release is installed.

set -eu

before=/var/lib/netdata-manager/before
guards=/run/systemd/system/netdata.service.d

# So that a test can look at the time in between.
while [ -e /run/hold-migration ]; do sleep 0.2; done

if [ ! -e "${before}" ] && [ ! -e "${guards}/netdata-migrate.conf" ]; then
  echo "nothing to do"
  exit 0
fi
[ ! -d /real/layout-0 ] || /usr/sbin/nd-manager update --from /real/layout-0

was_active=
! systemctl --quiet is-active netdata.service || was_active=1
# In this order: without the guard, a reload makes systemd 239 apply the new watchdog to the old Agent, and kill it.
systemctl stop netdata.service
rm -f "${guards}/netdata-migrate.conf"
systemctl daemon-reload
if [ -n "${was_active}" ] || systemctl --quiet is-enabled netdata.service; then
  systemctl start netdata.service
fi
rm -f "${before}"
echo "done"
