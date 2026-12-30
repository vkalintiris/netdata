#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# What the daemon does with files while it is root. It runs in a container of its own that is removed at the end, without
# a network, and only with files that it makes there.
#   as-root.sh PROGRAM [UNIT-TESTS...]    the daemon, and test programs of crates that are to run as root too
set -u
IMAGE=${IMAGE:-debian:trixie}

if [ "${1:-}" != inside ]; then
  [ $# -gt 0 ] || { echo "usage: $0 PROGRAM [UNIT-TESTS...]" >&2; exit 2; }
  mounts=(-v "$(realpath "$0"):/as-root.sh:ro" -v "$(realpath "$1"):/netdata:ro")
  shift
  for program in "$@"; do mounts+=(-v "$(realpath "$program"):/unit/$(basename "$program"):ro"); done
  exec docker run --rm --init --network none "${mounts[@]}" "$IMAGE" bash /as-root.sh inside
fi
[ -f /.dockerenv ] && [ "$(id -u)" = 0 ] || { echo "only for root in a container" >&2; exit 2; }

FAILED=0
check() { # NAME COMMAND...
  local name=$1; shift
  if "$@"; then echo "ok      $name"; else echo "FAILED  $name"; FAILED=1; fi
}
is() { [ "$1" = "$2" ] || { echo "        '$1' is not '$2'"; return 1; }; }
owner() { stat -c %U:%G "$1"; }

useradd --system --uid 201 --user-group netdata
useradd --system --uid 202 --user-group somebody

# new directories in $T
fresh() {
  T=$(mktemp -d /srv/test.XXXX); chmod 755 "$T"
  mkdir "$T"/{etc,stock,data,plugins,web}
  printf '#!/bin/sh\n' > "$T/plugins/system-info.sh"; chmod 755 "$T/plugins/system-info.sh"
  cat > "$T/etc/netdata.conf" <<C
[global]
 crash reports = off
 hostname = tester
 run as user = netdata
[directories]
 config = $T/etc
 stock config = $T/stock
 stock data = $T/data
 plugins = $T/plugins
 web = $T/web
 cache = $T/cache
 lib = $T/lib
 log = $T/log
 home = $T
 registry = $T/lib/registry
[web]
 bind to = unix:$T/web.sock
[statsd]
 enabled = no
C
  mkdir "$T/run"
}
# the directories as a run before left them
used() { fresh; mkdir -p "$T"/{cache,lib,log}; chown netdata: "$T"/{run,cache,lib,log}; }
# a file of root that nobody may touch
victim() { mkdir -p "$T/root"; echo "do not touch" > "$T/root/$1"; chmod 600 "$T/root/$1"; }
untouched() { is "$(cat "$T/root/$1") $(stat -c '%U:%G %a' "$T/root/$1")" "do not touch root:root 600"; }

# only in the background: it takes the place of its shell, so that $! is the daemon
daemon() { export NETDATA_RUN_DIR=$T/run DISABLE_TELEMETRY=1; exec /netdata -D -c "$T/etc/netdata.conf" -P "$T/run/netdata.pid" "$@"; }
soon() { for _ in $(seq 600); do "$@" && return; sleep 0.1; done; return 1; }
reopened() { grep -qs "re-opened" "$1"; }
is_up() { [ -S "$T/run/netdata.pipe" ]; }
wait_up() { for _ in $(seq 300); do is_up && return; sleep 0.1; done; echo "        it does not start"; cat "$T/err"; return 1; }
start() { daemon > "$T/out" 2> "$T/err" & PID=$!; wait_up; }
stop() { kill -TERM "$PID"; wait "$PID"; rm -f "$T/run/netdata.pipe"; }
run() { start && stop; }
uid() { awk '/^Uid:/ {print $2, $3, $4}' "/proc/$PID/status"; }

echo "== new directories, and a second start"
fresh
for round in first second; do
  check "$round start" start
  check "it is netdata" is "$(uid)" "201 201 201"
  check "pid file" is "$(cat "$T/run/netdata.pid")" "$PID"
  names="run run/netdata.pid cache lib lib/netdata.lock log log/daemon.log \
    log/collector.log log/access.log log/health.log lib/cloud.d \
    lib/registry lib/registry/netdata.public.unique.id"
  for name in $names; do
    check "owner of $name" is "$(owner "$T/$name")" netdata:netdata
  done
  check "all may use the web socket" is "$(stat -c %a "$T/web.sock")" 666
  if [ $round = first ]; then
    GUID=$(cat "$T/lib/registry/netdata.public.unique.id")
  else
    check "the identity stays" is "$(cat "$T/lib/registry/netdata.public.unique.id")" "$GUID"
  fi
  [ $round = first ] || check "the log behind the link goes on" grep -q "started on pid $PID" "$T/log/kept"
  mv "$T/log/daemon.log" "$T/log/daemon.log.1"
  kill -HUP "$PID"; soon reopened "$T/log/daemon.log"
  check "a new log after rotation" is "$(owner "$T/log/daemon.log")" netdata:netdata
  mv "$T/log/daemon.log" "$T/log/kept"; ln -s kept "$T/log/daemon.log"; chown -h netdata: "$T/log/daemon.log"
  : > "$T/log/kept"; kill -HUP "$PID"
  check "a link after rotation" soon reopened "$T/log/kept"
  stop
  # the identity is not to come from here
  rm -f "$T"/{lib,cache}/status-netdata*.json /tmp/status-netdata*.json /run/status-netdata*.json
  # the link to a file of netdata stays for the second start
done

echo "== directories of data behind links"
fresh; mkdir -p "$T"/disk/{cache/dbengine,lib,log}; touch "$T/disk/cache/dbengine/x"
for name in cache lib log; do ln -s "$T/disk/$name" "$T/$name"; done
check start run
for name in cache cache/dbengine cache/dbengine/x lib lib/registry log log/daemon.log; do
  check "owner of $name" is "$(owner "$T/disk/$name")" netdata:netdata
done
check "the links stay as they are" is "$(owner "$T/lib")" root:root

echo "== in the background"
fresh
for round in first second; do
  (exec 2> "$T/err"; export NETDATA_RUN_DIR=$T/run DISABLE_TELEMETRY=1
   /netdata -c "$T/etc/netdata.conf" -P "$T/run/netdata.pid" > "$T/out")
  check "$round start returns" test $? = 0
  check "$round start" wait_up
  PID=$(cat "$T/run/netdata.pid")
  check "it is netdata" is "$(uid)" "201 201 201"
  check "it leads no session" test "$(cut -d' ' -f6 "/proc/$PID/stat")" != "$PID"
  check "it logs" grep -q "started on pid $PID" "$T/log/daemon.log"
  check "owner of the pid file" is "$(owner "$T/run/netdata.pid")" netdata:netdata
  kill -TERM "$PID"
  gone() { [ ! -d "/proc/$PID" ]; }
  check "it ends" soon gone
  check "the pid file is removed" test ! -e "$T/run/netdata.pid"
done

echo "== other names of the standard streams, set as the log or in a link"
for name in /dev/fd/1 /dev/fd/2 /proc/self/fd/1 /proc/self/fd/2; do
  for how in set link; do
    used
    if [ $how = set ]; then
      sed -i "s|^\[web\]|[logs]\n daemon = $name\n[web]|" "$T/etc/netdata.conf"
    else
      ln -s $name "$T/log/daemon.log"; chown -h netdata: "$T/log/daemon.log"
    fi
    { daemon 2>&1 & echo $! > "$T/pid"; wait; } | cat > "$T/err" &
    wait_up || FAILED=1
    kill -TERM "$(cat "$T/pid")"; wait
    check "$name $how: it logs" grep -q "netdata started on pid" "$T/err"
    check "$name $how: no complaint" is "$(grep -c "Cannot open log file" "$T/err")" 0
  done
done

echo "== the links of the images for containers"
for kind in pipe file terminal; do
  used
  for name in access aclk collector health; do ln -s /dev/stdout "$T/log/$name.log"; done
  ln -s /dev/stderr "$T/log/daemon.log"
  chown -h netdata: "$T"/log/*
  case $kind in
    pipe) { daemon 2>&1 & echo $! > "$T/pid"; wait; } | cat > "$T/err" & ;;
    file) daemon > "$T/out" 2> "$T/err" & echo $! > "$T/pid" ;;
    terminal)
      export -f daemon; export T SHELL=/bin/bash
      script -qfc 'daemon & echo $! > "$T/pid"; wait' "$T/err" < /dev/null > /dev/null & ;;
  esac
  check "$kind: start" wait_up
  PID=$(cat "$T/pid");
  kill -TERM "$PID"; wait
  check "$kind: it logs" grep -q "netdata started on pid" "$T/err"
  check "$kind: no complaint" is "$(grep -c "Cannot open log file\|Cannot chown\|Cannot change the owner" "$T/err")" 0
done

echo "== links and names that lead to files of root"
used
for name in pid log hard-log hard-cache hard-lib stock; do victim $name; done
ln -s "$T/root/pid" "$T/run/netdata.pid"
ln -s "$T/root/log" "$T/log/daemon.log"
ln -s "$T/root/new" "$T/log/health.log"
ln "$T/root/hard-log" "$T/log/collector.log"
ln "$T/root/hard-cache" "$T/cache/x"
ln "$T/root/hard-lib" "$T/lib/x"
ln -s "$T/root" "$T/cache/dir"
ln -s "$T/root" "$T/lib/registry"
chown -h netdata: "$T/run/netdata.pid" "$T/log/daemon.log" "$T/log/health.log" "$T/cache/dir" "$T/lib/registry"
check start run
for name in pid log hard-log hard-cache hard-lib stock; do check "$name is as before" untouched $name; done
check "nothing was made behind a link" is "$(ls "$T/root" | wc -l)" 6
check "an identity that is not saved is told of" grep -q "level=critical.*cannot save the GUID" "$T/err"
check "the directory is as before" is "$(owner "$T/root")" root:root
check "the administrator is told what to do" grep -q "Cannot open log file.*netdata.conf" "$T/err"
check "the pid file is refused" grep -q "Failed to open pidfile" "$T/err"
check "the names are refused" grep -q "cache/x' is not given to 201:201.*several names" "$T/err"
grep -h "Cannot open log\|pidfile\|not given" "$T/err" | sed 's/.* msg=/        /'

echo "== a pid file with several names"
used; victim pid; ln "$T/root/pid" "$T/run/netdata.pid"
check start run
check "it is as before" untouched pid

echo "== locks behind links"
used; mkdir "$T/root" "$T/lib/registry"
ln -s "$T/root/a" "$T/lib/netdata.lock"; ln -s "$T/root/b" "$T/lib/registry/netdata.public.unique.id.lock"
chown -hR netdata: "$T/lib"
check start run
check "nothing was made behind them" is "$(ls "$T/root" | wc -l)" 0
check "it is told" grep -q "Cannot lock the directory" "$T/log/daemon.log"

echo "== the identity behind a link to a directory of netdata"
used; mkdir "$T/disk"; ln -s "$T/disk" "$T/lib/registry"; chown -h netdata: "$T/disk" "$T/lib/registry"
check start run
check "it is saved" test -s "$T/disk/netdata.public.unique.id"

echo "== entries that change during the start"
used; victim file; mkdir "$T/cache/dir" "$T/cache/other"; ln "$T/root/file" "$T/cache/other/name"
chown -h netdata: "$T/cache"/*
cat > "$T/swap" <<C
cd "$T/cache"
while :; do
  mv -T dir kept; ln -s "$T/root" dir; rm dir; mv -T kept dir
  touch file; rm file; ln -s "$T/root/file" file; rm file
done
C
setpriv --reuid 201 --regid 201 --clear-groups bash "$T/swap" 2> /dev/null & SWAP=$!
for _ in $(seq 15); do run || FAILED=1; done
kill "$SWAP"; wait "$SWAP" 2> /dev/null
check "the file is as before" untouched file
check "the directory is as before" is "$(owner "$T/root")" root:root

echo "== a run as root"
used; sed -i 's/run as user = netdata/run as user = root/' "$T/etc/netdata.conf"
victim log; ln -s "$T/root/log" "$T/log/daemon.log"; chown -h netdata: "$T/log/daemon.log"
# the second start finds a directory that is root's already
for round in first second; do
  check "$round start" start
  check "it is root" is "$(uid)" "0 0 0"
  # where stderr goes, which has the lines of the log that is refused
  : > "$T/log/collector.log"; kill -HUP "$PID"
  check "$round: the logs are opened again" soon reopened "$T/log/collector.log"
  stop
  check "$round: the log behind the link is as before" untouched log
done
check "owner of lib" is "$(owner "$T/lib")" root:root

echo "== links of root in directories of root"
used; mkdir "$T/disk"
sed -i "s|^\[web\]|[logs]\n daemon = $T/logs/daemon.log\n[web]|" "$T/etc/netdata.conf"
mkdir "$T/logs"; ln -s "$T/disk/daemon.log" "$T/logs/daemon.log"
check start run
check "it is made behind the link" is "$(owner "$T/disk/daemon.log")" netdata:netdata
check "it is used" grep -q "started on pid" "$T/disk/daemon.log"

echo "== a user without a name"
used; sed -i 's/run as user = netdata//' "$T/etc/netdata.conf"; chown -R 1234:1234 "$T"
daemon_1234() { export NETDATA_RUN_DIR=$T/run DISABLE_TELEMETRY=1; exec setpriv --reuid 1234 --regid 1234 --clear-groups \
  /netdata -D -c "$T/etc/netdata.conf" -P "$T/run/netdata.pid"; }
daemon_1234 > "$T/out" 2> "$T/err" & PID=$!
check start wait_up
check "it is 1234" is "$(uid)" "1234 1234 1234"
stop
check "it says who it is" grep -q "with the id 1234" "$T/log/daemon.log"
check "it does not try to switch" is "$(grep -c "Cannot switch" "$T/log/daemon.log")" 0

echo "== 100000 files"
used; mkdir "$T/cache/many"; (cd "$T/cache/many" && seq 100000 | xargs touch)
for what in "of root" "of netdata"; do
  check "start with files $what" run
  grep -ho "in *[0-9]* ms, become daemon" "$T/log/daemon.log" | tail -1 | sed "s/^/        /"
done
check "all have the owner" is "$(find "$T/cache" ! -user netdata | wc -l)" 0

for program in /unit/*; do
  [ -e "$program" ] || continue
  echo "== $(basename "$program")"
  check "its tests" "$program" --quiet
done
[ "$FAILED" = 0 ] && echo "ALL PASSED"
exit "$FAILED"
