#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs in the container of run-service.sh. Nothing here depends on how fast the machine is: every wait has a generous
# limit, and what must not happen too early is measured with time stamps.

set -u

prefix=/opt/netdata
releases=/opt/releases
plugins=${releases}/releases/one/tree/usr/libexec/netdata/plugins.d
custom=${prefix}/etc/netdata/custom-plugins.d
failed=0

report() { # NAME STATUS [DETAIL]
  if [ "$2" -eq 0 ]; then
    echo "ok   $1${3:+ ($3)}"
  else
    echo "FAIL $1${3:+ ($3)}"
    failed=$((failed + 1))
  fi
}

within() { # SECONDS COMMAND...
  local end=$((SECONDS + $1))
  shift
  until "$@"; do
    [ ${SECONDS} -lt ${end} ] || return 1
    sleep 0.2
  done
}

property() { systemctl show --value -p "$1" netdata; }
manager() { property MainPID; }
process() { ps -eo pid=,ppid=,comm= | awk -v p="$(manager)" -v c="${1:0:15}" '$2 == p && $3 == c { print $1; exit }'; }
running() { [ -n "$(process "$1")" ]; }
status() { awk -v f="$2:" '$1 == f { $1 = ""; print substr($0, 2) }' "/proc/$1/status"; }
api() { curl -sf --max-time 5 "http://localhost:19999/api/v1/$1"; }
has_chart() { api charts | grep -q "\"$1\""; }
up() { api info >/dev/null; }
active() { [ "$(property ActiveState)" = active ]; }
journal() { journalctl --namespace=netdata -o cat --no-pager 2>/dev/null; }
logged() { journal | grep -qF -- "$1"; }
none_left() { ! pgrep -u netdata >/dev/null && ! pgrep -x nd-manager >/dev/null; }

# ---------------------------------------------------------------------------------------------------------------------
# An installation with one release

useradd --system --home-dir ${prefix}/var/lib/netdata netdata
mkdir -p "${plugins}" ${releases}/releases/one/tree/usr/{sbin,lib/netdata/nd-manager,lib/netdata/conf.d,share/netdata/web}
ln -s releases/one/tree ${releases}/current
tree=${releases}/releases/one/tree
install -m 0755 /src/agent/netdata "${tree}/usr/sbin/"
install -m 0755 /src/agent/apps.plugin /src/agent/slabinfo.plugin "${plugins}/"
install -m 0644 /src/apps_groups.conf "${tree}/usr/lib/netdata/conf.d/"
install -m 0644 /src/policy.json "${tree}/usr/lib/netdata/nd-manager/"
install -m 0755 /src/nd-manager /usr/sbin/nd-manager
# The directory for logs exists and belongs to root, and those for the cache and the state are missing.
mkdir -p "${custom}" ${prefix}/var/{cache,lib,log/netdata}
ln -s ${releases}/current/usr ${prefix}/usr
cat > ${prefix}/etc/netdata/netdata.conf <<'CONF'
[db]
  mode = ram
[ml]
  enabled = no
[plugins]
  slabinfo = yes
  check for new plugins every = 5
[web]
  bind to = localhost:19999 localhost:81
CONF
cat > "${custom}/custom.plugin" <<'PLUGIN'
#!/bin/sh
echo "CHART custom.privileges '' 'x' 'u' custom custom.privileges line 1 1"
echo "DIMENSION a '' absolute 1 1"
{ id -u; grep -E '^(CapPrm|CapEff|CapAmb|CapInh):' /proc/self/status; } > /tmp/custom.status
while :; do printf 'BEGIN custom.privileges\nSET a = 1\nEND\n' || exit 1; sleep 1; done
PLUGIN
chmod 0755 "${custom}/custom.plugin"

# The store here is not one that 'nd-manager run' made.
sed -e "s#^ExecStart=.*#ExecStart=/usr/sbin/nd-manager --release ${releases}/current -P /run/netdata/netdata.pid -D#" \
  -e "s#@configdir_POST@#${prefix}/etc/netdata#" \
  -e "s#@\(cache\|log\)dir_POST@#${prefix}/var/\1/netdata#; s#@varlibdir_POST@#${prefix}/var/lib/netdata#" \
  /src/unit > /etc/systemd/system/netdata.service
grep -n '@' /etc/systemd/system/netdata.service
mkdir -p /etc/systemd/system/netdata.service.d
cat > /etc/systemd/system/netdata.service.d/test.conf <<'CONF'
[Service]
RestartSec=1
WatchdogSec=9
Environment=ND_SERVICE_SECRET=from-the-administrator LD_BIND_NOW=1 DISABLE_TELEMETRY=1
CONF

within 60 systemctl is-system-running --quiet || within 1 systemctl start dbus.socket 2>/dev/null
systemctl daemon-reload

# ---------------------------------------------------------------------------------------------------------------------
echo "systemd $(systemctl --version | sed -n '1s/systemd \([0-9]*\).*/\1/p')"

# The first start of slabinfo.plugin fails: others could change it.
chmod o+w "${plugins}/slabinfo.plugin"
systemctl start netdata
report "the unit starts" $?
within 60 up
report "the Agent answers" $?
report "the unit has no unknown settings" "$(journalctl -b --no-pager | grep -c 'netdata.service.*\(Unknown\|Failed to parse\|ignoring\)')"

agent=$(process netdata)
report "the Agent is not root" "$([ "$(status "${agent}" Uid | cut -f1 -d' ')" = "$(id -u netdata)" ]; echo $?)"
report "the Agent runs from the release, not the link" \
  "$([ "$(readlink "/proc/${agent}/exe")" = "${tree}/usr/sbin/netdata" ]; echo $?)"
owners=$(stat -c %U ${prefix}/var/{cache,lib,log}/netdata | tr '\n' ' ')
report "the Agent has its directories" "$([ "${owners}" = "netdata netdata netdata " ]; echo $?)" "${owners}"
curl -sf --max-time 5 http://localhost:81/api/v1/info >/dev/null
report "the Agent listens below port 1024" $?
tr '\0' '\n' < "/proc/${agent}/environ" | grep -q '^ND_SERVICE_SECRET=from-the-administrator$'
report "the Agent has the environment of the service" $?

within 60 running apps.plugin
report "apps.plugin runs under the manager" $?
apps=$(process apps.plugin)
report "apps.plugin has two capabilities" "$([ "$(status "${apps}" CapEff)" = 0000000000080004 ]; echo $?)" \
  "$(status "${apps}" CapEff)"
within 60 has_chart user.root_fds_open
report "apps.plugin delivers to the Agent" $?
report "a plugin without service_env does not see the secret" \
  "$(tr '\0' '\n' < "/proc/${apps}/environ" | grep -c '^ND_SERVICE_SECRET\|^LD_BIND_NOW')"

# ---------------------------------------------------------------------------------------------------------------------
within 60 has_chart custom.privileges
report "a custom plugin runs and delivers" $?
# The inheritable set stays, but gives nothing without a file that has the same capability.
grep -E '^(CapPrm|CapEff|CapAmb):' /tmp/custom.status | grep -qv '0000000000000000$'
report "a custom plugin has no capabilities, though the Agent has one" $((1 - $?)) \
  "$(tr -s '\t\n' '  ' < /tmp/custom.status)"
report "a custom plugin is not a child of the manager" "$(running custom.plugin; echo $((1 - $?)))"

# ---------------------------------------------------------------------------------------------------------------------
within 60 logged "can be changed by users other than root"
report "the reason for a failed start is logged" $?
refused=$(date +%s)
report "slabinfo.plugin does not run" "$(running slabinfo.plugin; echo $((1 - $?)))"
chmod o-w "${plugins}/slabinfo.plugin"
within 100 running slabinfo.plugin
report "the Agent starts it again later" $? "$(($(date +%s) - refused)) s after"
within 60 has_chart mem.slabmemory
report "slabinfo.plugin delivers to the Agent" $?

# ---------------------------------------------------------------------------------------------------------------------
kill -KILL "$(process apps.plugin)"
within 100 eval '[ -n "$(process apps.plugin)" ] && [ "$(process apps.plugin)" != "'"${apps}"'" ]'
report "a plugin that was killed comes back" $?

# ---------------------------------------------------------------------------------------------------------------------
# They mean something to the Agent, and reach the manager too. They end some plugins, which come back.
old=$(manager)
old_agent=$(process netdata)
for signal in HUP USR1 USR2; do
  systemctl kill -s "${signal}" netdata
  sleep 1
done
report "signals for the Agent do not end the manager" \
  "$([ "$(manager)" = "${old}" ] && [ "$(process netdata)" = "${old_agent}" ] && active; echo $?)"

# ---------------------------------------------------------------------------------------------------------------------
fed=$(property WatchdogTimestampMonotonic)
within 30 eval '[ "$(property WatchdogTimestampMonotonic)" != "'"${fed}"'" ]'
report "the manager feeds the watchdog" $?
old=$(manager)
old_agent=$(process netdata)
kill -STOP "${old}"
frozen=$(date +%s)
within 60 eval '[ "$(manager)" != "'"${old}"'" ] && active'
report "a frozen manager is replaced" $? "$(($(date +%s) - frozen)) s after"
report "nothing of the frozen one is left" "$([ ! -e "/proc/${old_agent}" ]; echo $?)"
within 60 up
report "the Agent answers again" $?
report "systemd says why" "$([ "$(journalctl -b --no-pager | grep -c "netdata.service: Watchdog timeout")" -ge 1 ]; echo $?)"

# ---------------------------------------------------------------------------------------------------------------------
old=$(manager)
old_agent=$(process netdata)
within 60 running apps.plugin
apps=$(process apps.plugin)
kill -KILL "${old}"
within 60 eval '[ "$(manager)" != "'"${old}"'" ] && active'
report "a manager that died is replaced" $?
report "nothing outlives a manager that died" "$([ ! -e "/proc/${old_agent}" ] && [ ! -e "/proc/${apps}" ]; echo $?)"
within 60 up

# ---------------------------------------------------------------------------------------------------------------------
old=$(manager)
kill -KILL "$(process netdata)"
within 60 eval '[ "$(manager)" != "'"${old}"'" ] && active'
report "the service restarts when the Agent dies" $?
within 60 up
within 60 running apps.plugin

# ---------------------------------------------------------------------------------------------------------------------
before=$(date +%s%N)
systemctl stop netdata
report "the unit stops" $? "$((($(date +%s%N) - before) / 1000000)) ms"
report "the stop was clean" "$([ "$(property Result)" = success ]; echo $?)" "$(property Result), $(property ExecMainStatus)"
none_left
report "nothing is left" $?

[ ${failed} -eq 0 ] || { journal | grep -a 'nd-manager\|SPAWN MANAGER\|level=error' | tail -25; journalctl -b --no-pager -u netdata | tail -30; }
echo "${failed} failures"
[ ${failed} -eq 0 ]
