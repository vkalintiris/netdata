#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs in a container of run-release.sh, with the bash of the release. It uses only what every system has, and the curl
# of the release.

set -u

store=/opt/store/releases
curl=/src/tree/bin/curl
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

same() { [ "$1" = "$2" ]; }
get() { "${curl}" -sf --max-time 10 "http://localhost:19999$1"; }
up() { get /api/v1/info >/dev/null; }
has_chart() { get /api/v1/charts | grep -q "\"$1\""; }
stock_alerts() { get '/api/v1/alarms?all' | grep -q "file=${first}/usr/lib/netdata/conf.d/health.d/"; }
active() { readlink -f "${store}/current"; }
status() { sed -n "s/^$2:[[:space:]]*\([^[:space:]]*\).*/\1/p" "/proc/$1/status" 2>/dev/null; }
variable() { tr '\0' '\n' 2>/dev/null < "/proc/$1/environ" | sed -n "s/^$2=//p"; }

process() { # NAME, as the kernel has it
  local dir
  for dir in /proc/[0-9]*; do
    [ "$(status "${dir#/proc/}" Name)" = "${1:0:15}" ] && [ "$(status "${dir#/proc/}" State)" != Z ] && echo "${dir#/proc/}" && return
  done
  return 1
}
running() { process "$1" >/dev/null; }
none_left() {
  local dir
  for dir in /proc/[0-9]*; do
    case "$(readlink "${dir}/exe")" in "${store}"/*|/usr/sbin/nd-manager) return 1 ;; esac
  done
}

# ---------------------------------------------------------------------------------------------------------------------
# A system with nothing but nd-manager and a store

if command -v useradd >/dev/null; then
  useradd --system --user-group --home-dir /var/lib/netdata --shell /sbin/nologin netdata
else
  addgroup -S netdata && adduser -S -D -H -h /var/lib/netdata -s /sbin/nologin -G netdata netdata
fi
cp /src/nd-manager /usr/sbin/nd-manager
chmod 0755 /usr/sbin/nd-manager

if [ -x /src/store-tool ]; then
  second() { /src/store-tool "${store}" install-second; }
  rollback() { /src/store-tool "${store}" rollback; }
  verify() { /src/store-tool "${store}" verify; }
else
  mkdir -p "${store}/releases/one" "${store}/releases/two"
  cp -R /src/tree "${store}/releases/one/tree"
  chown -R 0:0 "${store}"
  chmod -R u=rwX,go=rX "${store}"
  cp -al "${store}/releases/one/tree" "${store}/releases/two/" 2>/dev/null ||
    cp -a "${store}/releases/one/tree" "${store}/releases/two/"
  switch() { ln -sfn "releases/$1/tree" "${store}/current"; }
  second() { switch two; }
  rollback() { switch one; }
  # The time of a change of the inode shows more than what others can set back. The second one: only its links are new.
  list() { (cd "${store}/releases" && find . -type f -exec cksum {} + && find . -exec stat -c '%n %a %u %g %Y' {} +) | sort; }
  verify() { list > /tmp/after; same "$(cksum < /tmp/before)" "$(cksum < /tmp/after)"; }
  list > /tmp/before
  switch one
fi

mkdir -p /etc/netdata
# The eBPF plugins would load programs into the kernel of the host: run-shipped.sh tests them in a virtual machine.
cat > /etc/netdata/netdata.conf <<'CONF'
[plugins]
  ebpf = no
  ebpf-go = no
[ml]
  enabled = no
[web]
  bind to = localhost:19999
CONF
# An alert that fires at once, and a notification that shows what the script found.
mkdir /etc/netdata/health.d
cat > /etc/netdata/health.d/test.conf <<'CONF'
    alarm: nd_release_test
       on: netdata.uptime
     calc: 1
    every: 1s
     crit: $this > 0
       to: sysadmin
CONF
cat > /etc/netdata/health_alarm_notify.conf <<'CONF'
SEND_EMAIL="NO"
SEND_CUSTOM="YES"
DEFAULT_RECIPIENT_CUSTOM="test"
role_recipients_custom[sysadmin]="test"
custom_sender() {
  { echo "alert ${name}"; echo "stock ${NETDATA_STOCK_CONFIG_DIR}"; echo "curl $(command -v curl)"; echo "bash ${BASH}"; } > /tmp/notified.new
  mv /tmp/notified.new /tmp/notified
  sent=1
}
CONF

if [ -d /run/systemd/system ] || [ "$(cat /proc/1/comm)" = systemd ]; then
  # The store here is not one that 'nd-manager run' made.
  sed -e "s#^ExecStart=.*#ExecStart=/usr/sbin/nd-manager --release ${store}/current -P /run/netdata/netdata.pid -D#" \
    -e "s#@configdir_POST@#/etc/netdata#" \
    -e "s#@\(cache\|log\)dir_POST@#/var/\1/netdata#; s#@varlibdir_POST@#/var/lib/netdata#" \
    /src/unit > /etc/systemd/system/netdata.service
  mkdir -p /etc/systemd/system/netdata.service.d
  printf '[Service]\nEnvironment=DISABLE_TELEMETRY=1\n' > /etc/systemd/system/netdata.service.d/test.conf
  within 60 systemctl is-system-running --quiet || within 1 systemctl start dbus.socket 2>/dev/null
  systemctl daemon-reload
  start() { systemctl start netdata; }
  stop() { systemctl stop netdata && same "$(systemctl show --value -p Result netdata)" success; }
  log() { journalctl --namespace=netdata -o cat --no-pager 2>/dev/null; journalctl -b --no-pager -u netdata; }
else
  : > /tmp/log
  start() {
    DISABLE_TELEMETRY=1 /usr/sbin/nd-manager --release "${store}/current" -D < /dev/null >> /tmp/log 2>&1 &
    manager=$!
  }
  stop() { kill -TERM "${manager}" && wait "${manager}"; }
  log() { cat /tmp/log /var/log/netdata/*.log 2>/dev/null; }
fi

# ---------------------------------------------------------------------------------------------------------------------

started() { # Checks that belong to every start
  local release exe dir other=0 agent
  release=$(active)
  start
  within 90 up
  report "$1: the Agent answers" $?
  agent=$(process netdata)
  report "$1: it runs from the active release" "$(same "$(readlink "/proc/${agent}/exe")" "${release}/usr/sbin/netdata"; echo $?)"
  within 60 running go.d.plugin
  report "$1: go.d.plugin runs" $?
  within 60 running apps.plugin
  report "$1: apps.plugin runs" $?
  within 90 has_chart user.root_processes
  report "$1: it delivers" $?
  for dir in /proc/[0-9]*; do
    exe=$(readlink "${dir}/exe")
    case "${exe}" in
      "${release}"/*) ;;
      "${store}"/*) echo "     ${exe}"; other=1 ;;
    esac
  done
  report "$1: nothing runs from another release" ${other}
}

first=$(active)
started first
agent=$(process netdata)

report "no eBPF plugin runs" "$(! running ebpf.plugin && ! running ebpf-go.plugin; echo $?)"
echo "     certificates: $(variable "${agent}" SSL_CERT_FILE)"
report "the Agent has CA certificates" "$(test -s "$(variable "${agent}" SSL_CERT_FILE)"; echo $?)"
report "the dashboard is served" "$(same "$(get / | cksum)" "$(cksum < "${first}/usr/share/netdata/web/index.html")"; echo $?)"
report "state is in /var" "$([ -d /var/cache/netdata/dbengine ] && [ -s /var/lib/netdata/registry/netdata.public.unique.id ]; echo $?)"
answer=$("${store}/current/usr/sbin/netdatacli" ping)
report "netdatacli works" "$(same "${answer}" pong; echo $?)" "${answer}"
within 60 stock_alerts
report "stock alerts are loaded" $?
within 90 test -s /tmp/notified
report "a notification was sent with the files of the release" \
  "$(within 1 test -s /tmp/notified && grep -qx "stock ${first}/usr/lib/netdata/conf.d" /tmp/notified &&
    grep -qx "curl ${first}/bin/curl" /tmp/notified; echo $?)" "$(tr '\n' ' ' < /tmp/notified 2>/dev/null)"
echo "     plugins: $(for d in /proc/[0-9]*; do e=$(readlink "$d/exe"); case "$e" in "${first}"/usr/libexec/*) echo "${e##*/}" ;; esac; done | sort -u | tr '\n' ' ')"

# ---------------------------------------------------------------------------------------------------------------------
guid=$(cat /var/lib/netdata/registry/netdata.public.unique.id)
second
report "an update while the Agent runs" "$([ "$(active)" != "${first}" ]; echo $?)"
# What starts later must not come from the new release.
kill -KILL "$(process apps.plugin)"
within 100 running apps.plugin
report "the Agent keeps its release" "$(same "$(readlink "/proc/$(process apps.plugin)/exe")" "${first}/usr/libexec/netdata/plugins.d/apps.plugin"; echo $?)"
stop
report "the stop was clean" $?
none_left
report "nothing is left" $?
started second
stop
report "the second stop was clean" $?
rollback
report "a rollback" "$(same "$(active)" "${first}"; echo $?)"
started rollback
report "the identity stays" "$(same "$(cat /var/lib/netdata/registry/netdata.public.unique.id)" "${guid}"; echo $?)"
stop
report "the last stop was clean" $?
none_left
report "nothing is left at the end" $?

# ---------------------------------------------------------------------------------------------------------------------
verify
report "nothing was written into a release" $?
strays=$(log | grep -oE '(^|[^a-zA-Z0-9_/.-])/(opt/netdata|netdata-release|usr/(libexec|lib|share)/netdata|usr/sbin/(nd-|netdata))[^ ,:"'"'"']*' | grep -v nd-manager | sort | uniq -c)
report "no message names a path outside of the release" "$(test -z "${strays}"; echo $?)" "${strays}"

[ ${failed} -eq 0 ] || log | grep -a 'nd-manager\|SPAWN MANAGER\|level=error\|level=alert' | tail -40
echo "${failed} failures"
[ ${failed} -eq 0 ]
