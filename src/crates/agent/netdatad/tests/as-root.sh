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
  exec docker run --rm --init --network none --memory 3g "${mounts[@]}" "$IMAGE" bash /as-root.sh inside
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

# only in the background, by the command $WITH if that is set: it takes the place of its shell, so that $! is the daemon
daemon() { export NETDATA_RUN_DIR=$T/run DISABLE_TELEMETRY=1; exec ${WITH:-} /netdata -D -c "$T/etc/netdata.conf" -P "$T/run/netdata.pid" "$@"; }
soon() { for _ in $(seq 600); do "$@" && return; sleep 0.1; done; return 1; }
reopened() { grep -qs "re-opened" "$1"; }
is_up() { [ -S "$T/run/netdata.pipe" ]; }
wait_up() { for _ in $(seq 300); do is_up && return; sleep 0.1; done; echo "        it does not start"; cat "$T/err"; return 1; }
start() { daemon > "$T/out" 2> "$T/err" & PID=$!; wait_up; }
stop() { kill -TERM "$PID"; wait "$PID"; rm -f "$T/run/netdata.pipe"; }
gone() { [ ! -d "/proc/$PID" ]; }
run() { start && stop; }
# a start that ends by itself, since root would use a link of others: NAME LINK
refuses() {
  daemon > "$T/out" 2> "$T/err" & PID=$!
  if soon gone; then wait "$PID"; check "$1: the start ends" is $? 1; else check "$1: the start ends" false; stop; fi
  # stderr goes to the log of the collectors
  check "$1: it says which link and what to do" grep -qs "'$2'.*chown -h root" "$T"/log/{daemon,collector}.log
}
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
  check "it ends" soon gone
  check "the pid file is removed" test ! -e "$T/run/netdata.pid"
done

echo "== in the background with a log on stderr"
used; ln -s /dev/stderr "$T/log/daemon.log"
(export NETDATA_RUN_DIR=$T/run DISABLE_TELEMETRY=1
 /netdata -c "$T/etc/netdata.conf" -P "$T/run/netdata.pid" > "$T/out" 2> "$T/err")
check start wait_up
PID=$(cat "$T/run/netdata.pid"); : > "$T/err"
kill -HUP "$PID"; check "the logs are opened again on it" soon reopened "$T/err"
kill -TERM "$PID"; soon gone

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
  PID=$(cat "$T/pid")
  # the user of the daemon may not open these again
  kill -HUP "$PID"
  check "$kind: the logs are opened again" soon reopened "$T/err"
  [ $kind != file ] || check "stdout is not mixed with stderr" is "$(grep -c "re-opened" "$T/out")" 0
  kill -TERM "$PID"; wait
  check "$kind: it logs" grep -q "netdata started on pid" "$T/err"
  check "$kind: the file of stderr stays root's" is "$(owner "$T/err")" root:root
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
check "the file with the lines is named" grep -q "Cannot open log file.*stderr, which leads to '$T/err'" "$T/err"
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
as_root() { sed -i 's/run as user = netdata/run as user = root/' "$T/etc/netdata.conf"; }
used; as_root
# the second start finds directories that are root's already
for round in first second; do
  check "$round start" start
  check "it is root" is "$(uid)" "0 0 0"
  stop
done
check "owner of lib" is "$(owner "$T/lib")" root:root

echo "== a run as root with links that others made"
for link in log/daemon.log cache/netdata-meta.db cache/context-meta.db cache/dbengine-tier1 lib/registry cache/dbengine/deep/link; do
  used; as_root; victim data; mkdir -p "$T/cache/dbengine/deep"; ln -s "$T/root/data" "$T/$link"; chown -hR netdata: "$T/cache" "$T/$link"
  refuses "$link" "$T/$link"
  check "$link: what it leads to is as before" untouched data
  check "$link: it stays netdata's" is "$(owner "$T/$link")" netdata:netdata
done
used; as_root; mkdir "$T/disk"; ln -s "$T/disk" "$T/cache/dbengine-tier1"; chown -h netdata: "$T/cache/dbengine-tier1"
refuses "a wanted link" "$T/cache/dbengine-tier1"
chown -h root: "$T/cache/dbengine-tier1"
check "a wanted link that was given to root" run
check "it is used" test -n "$(ls "$T/disk")"
used; as_root; ln -s /dev/stdout "$T/log/health.log"; ln -s /dev/null "$T/log/access.log"; chown -h netdata: "$T"/log/*
check "names of the standard streams are no such links" run
for n in $(seq 30); do ln -s nothing "$T/cache/link$n"; done; chown -h netdata: "$T"/cache/link*
refuses "many links" "$T/cache/link[0-9]*"
check "many links: not all are named" grep -qs "and 10 more" "$T/log/daemon.log"

echo "== configuration that is no file of a sane size"
used; mkdir "$T/lib/cloud.d"; mkfifo "$T/lib/cloud.d/cloud.conf" "$T/etc/stream.conf" "$T/etc/.environment" "$T/etc/.install-type"
chown -R netdata: "$T/lib"
mkdir "$T/etc/ssl"; mkfifo "$T/etc/ssl/key.pem" "$T/etc/ssl/cert.pem"
check "it does not wait for a FIFO" run
check "it is told" grep -q "cannot read file.*cloud.conf.*not a regular file" "$T/err" "$T/log/daemon.log"
used; mkdir "$T/lib/cloud.d"; ln -s /dev/zero "$T/lib/cloud.d/cloud.conf"; ln -s /dev/null "$T/etc/stream.conf"
truncate -s 2G "$T/etc/.environment"
chown -hR netdata: "$T/lib"
check "it does not read a device without an end" run

echo "== a lock of the identity that somebody holds"
used; mkdir "$T/lib/registry"; chown -R netdata: "$T/lib"
flock "$T/lib/registry/netdata.public.unique.id.lock" sleep 60 & HOLDER=$!
soon test -e "$T/lib/registry/netdata.public.unique.id.lock"; chown netdata: "$T/lib/registry"/*
check "it starts without it" run
check "it is told" grep -q "level=critical.*cannot save the GUID.*holds the lock" "$T/err" "$T/log/daemon.log"
kill "$HOLDER"; wait "$HOLDER" 2> /dev/null

echo "== the identity behind links, by who made them"
ID=11111111-2222-4333-8444-555555555555
used; mkdir "$T/lib/registry" "$T/root"; echo $ID > "$T/root/id"; ln -s "$T/root/id" "$T/lib/registry/netdata.public.unique.id"
chown -hR netdata: "$T/lib"
check start run
check "a link of netdata to a file of root is not read" test "$(cat "$T/lib/registry/netdata.public.unique.id")" != $ID
check "the file is as before" is "$(cat "$T/root/id") $(owner "$T/root/id")" "$ID root:root"
for user in netdata root; do
  used; sed -i "s/run as user = netdata/run as user = $user/" "$T/etc/netdata.conf"
  mkdir "$T/root"; ln -s "$T/root" "$T/lib/registry"; chown -h netdata: "$T/lib/registry"
  # as a run as root leaves it
  chown root: "$T/lib"
  if [ $user = root ]; then refuses "start as $user" "$T/lib/registry"; else check "start as $user" run; fi
  check "a link of netdata in a directory of root is not used" is "$(ls "$T/root" | wc -l)" 0
  check "the directory is as before" is "$(owner "$T/root")" root:root
done
fresh; sed -i "s/run as user = netdata/run as user = root/" "$T/etc/netdata.conf"
mkdir -p "$T/root" "$T/lib/registry"; echo $ID > "$T/root/id"
ln -s "$T/root/id" "$T/lib/registry/netdata.public.unique.id"
check start run
check "a link of root is read" grep -rqs $ID "$T"/lib/status-netdata.json

# as Kubernetes mounts a config map or a secret
used; mkdir -p "$T/lib/registry/..2026"; echo $ID > "$T/lib/registry/..2026/netdata.public.unique.id"
ln -s ..2026 "$T/lib/registry/..data"; ln -s ..data/netdata.public.unique.id "$T/lib/registry/netdata.public.unique.id"
chmod 777 "$T/lib/registry"
check "the GUID of a config map: start" run
check "the GUID of a config map is read" grep -rqs $ID "$T"/lib/status-netdata.json
check "and stays" is "$(cat "$T/lib/registry/netdata.public.unique.id") $(stat -c %F "$T/lib/registry/netdata.public.unique.id")" "$ID symbolic link"
used; mkdir "$T/root"; echo $ID > "$T/root/netdata.public.unique.id"; ln -s "$T/root" "$T/lib/registry"
check "a registry that the administrator linked: start" run
check "its GUID is read" grep -rqs $ID "$T"/lib/status-netdata.json
check "it is as before" is "$(owner "$T/root") $(owner "$T/root/netdata.public.unique.id")" "root:root root:root"
used; mkdir "$T/lib/registry"; echo short > "$T/lib/registry/netdata.public.unique.id"; chown -R netdata: "$T/lib"
check "a damaged GUID: start" run
check "a damaged GUID: it is told" grep -q "level=critical.*the GUID of this node cannot be read" "$T/log/daemon.log" "$T/err"
used
check "no GUID: start" run
check "no GUID: nothing critical" is "$(cat "$T/log/daemon.log" "$T/err" | grep -c "level=critical.*GUID")" 0

echo "== status files in /tmp"
used; check start run
OLD=$(cat "$T/lib/registry/netdata.public.unique.id"); sed "s/$OLD/$ID/g" "$T/lib/status-netdata.json" > /srv/status
check "it has the identity" grep -q $ID /srv/status
for user in somebody netdata; do
  used; rm -f /tmp/status-netdata*.json; cp /srv/status /tmp/status-netdata.json; chown $user: /tmp/status-netdata.json
  check "start with one of $user" run
  got=$(cat "$T/lib/registry/netdata.public.unique.id")
  if [ $user = netdata ]; then check "it counts" is "$got" $ID; else check "it does not count" test "$got" != $ID; fi
done
rm -f /tmp/status-netdata*.json

echo "== root that cannot become the user"
IDS=$(id -G | tr ' ' '\n' | sort -n | xargs)
stays_root() {
  check "$1: start" start
  check "$1: it is root" is "$(uid)" "0 0 0"
  check "$1: its group too" is "$(awk '/^Gid:/ {print $2, $3, $4}' "/proc/$PID/status")" "0 0 0"
  check "$1: and its other groups" is "$(awk '/^Groups:/ {$1 = ""; print}' "/proc/$PID/status" | tr ' ' '\n' | sort -n | xargs)" "$IDS"
  stop
  check "$1: it is told" grep -q "level=critical.*stays root.*'$2'" "$T/log/daemon.log"
  check "$1: owner of lib" is "$(owner "$T/lib")" root:root
  check "$1: owner of the log" is "$(owner "$T/log/daemon.log")" root:root
}
for right in setuid setgid; do
  used
  # with the group that the service of systemd has
  WITH="setpriv --regid 201 --keep-groups --bounding-set=-$right"
  [ $right = setuid ] || WITH="setpriv --bounding-set=-$right"
  stays_root "without $right" netdata
  used; victim data; ln -s "$T/root/data" "$T/cache/netdata-meta.db"; chown -h netdata: "$T/cache"/*
  refuses "without $right" "$T/cache/netdata-meta.db"
  check "without $right: what the link leads to is as before" untouched data
done
WITH=
used; sed -i 's/run as user = netdata/run as user = nobody-here/' "$T/etc/netdata.conf"
stays_root "no such user" nobody-here
used; mv /etc/passwd /etc/passwd.kept; ln -s passwd /etc/passwd
(sleep 2; mv -T /etc/passwd.kept /etc/passwd) & 
check "a user that is unknown for a moment" start
check "it is netdata" is "$(uid)" "201 201 201"
stop

echo "== the maintenance of the databases by root"
for what in compact analyze meta-recover alert-cleanup; do
  used; mkdir "$T/root"
  for name in netdata-meta.db netdata-meta.db-wal .netdata-meta.db.recover netdata-meta.db.bad; do
    ln -s "$T/root/$name" "$T/cache/$name"
  done
  chown -hR netdata: "$T/cache"
  timeout 60 /netdata -c "$T/etc/netdata.conf" -W sqlite-$what > "$T/out" 2>&1
  check "$what: nothing is made behind a link" is "$(ls "$T/root" | wc -l)" 0
  used; run
  timeout 60 /netdata -c "$T/etc/netdata.conf" -W sqlite-$what > "$T/out" 2>&1
  check "$what: it works" is $? 0
  check "$what: all belongs to netdata" is "$(find "$T/cache" ! -user netdata | wc -l)" 0
done

used; run
sqlite=$(timeout 60 setpriv --bounding-set=-setuid /netdata -c "$T/etc/netdata.conf" -W sqlite-compact 2>&1); code=$?
check "without the user: it ends" is $code 1
check "without the user: it names the way out" grep -q -- "-u root" <<< "$sqlite"
timeout 60 setpriv --bounding-set=-setuid /netdata -c "$T/etc/netdata.conf" -u root -W sqlite-compact > "$T/out" 2>&1
check "as root when that is asked for" is $? 0
mkdir "$T/root"; mv "$T/cache/netdata-meta.db" "$T/root/kept.db"; ln -s "$T/root/kept.db" "$T/cache/netdata-meta.db"; chown -h netdata: "$T/cache/netdata-meta.db"
timeout 60 /netdata -c "$T/etc/netdata.conf" -u root -W sqlite-compact > "$T/out" 2>&1
check "as root with a link of netdata: it ends" is $? 1
check "it names the link" grep -q "'$T/cache/netdata-meta.db'.*chown -h root" "$T/out"

echo "== the configuration in a pipe"
used
for how in substitution stdin; do
  if [ $how = stdin ]; then
    { cat "$T/etc/netdata.conf"; } | { NETDATA_RUN_DIR=$T/run DISABLE_TELEMETRY=1 exec /netdata -D -c /dev/stdin -P "$T/run/netdata.pid"; } > "$T/out" 2> "$T/err" &
  else
    ( NETDATA_RUN_DIR=$T/run DISABLE_TELEMETRY=1 exec /netdata -D -c <(cat "$T/etc/netdata.conf") -P "$T/run/netdata.pid" ) > "$T/out" 2> "$T/err" &
  fi
  check "$how: start" wait_up
  PID=$(cat "$T/run/netdata.pid")
  check "$how: its settings are used" test -S "$T/web.sock"
  kill -TERM "$PID"; wait; rm -f "$T/run/netdata.pipe" "$T/web.sock"
done

echo "== the statsd socket"
is_open() { [ "$(stat -c '%a %U' "$1" 2>&1)" = "666 netdata" ]; }
used; sed -i "/^\[statsd\]/,\$ s|enabled = no|enabled = yes\n bind to = unix:$T/run/statsd.sock|" "$T/etc/netdata.conf"
for round in first second; do
  check "$round start" start
  check "$round: all may write" soon is_open "$T/run/statsd.sock"
  stop
done
victim data; rm -f "$T/run/statsd.sock"; cp "$T/root/data" "$T/run/statsd.sock"; chown netdata: "$T/run/statsd.sock"
check "a file in its place: start" start
check "a file in its place is not removed" is "$(cat "$T/run/statsd.sock")" "do not touch"
stop

echo "== a web socket in a directory of netdata"
socket() { used; mkdir "$T/dir" "$T/root"; sed -i "s|bind to = .*|bind to = unix:$T/dir/sub/web|" "$T/etc/netdata.conf"; }
# without a socket the daemon does not run
ends() { WITH="timeout 60" daemon > "$T/out" 2> "$T/err" & wait $!; check "it does not run" test $? = 1; }
answers() { perl -MIO::Socket::UNIX -e '$s = IO::Socket::UNIX->new($ARGV[0]) or exit 1; print $s "GET /api/v1/info HTTP/1.0\r\n\r\n"; $s->flush; exit(<$s> !~ /200 OK/)' "$1"; }
socket; mkdir "$T/dir/sub"; chown -R netdata: "$T/dir"
for round in first second; do
  check "$round start" start
  check "it answers" soon answers "$T/dir/sub/web"
  check "all may use it" is "$(stat -c %a "$T/dir/sub/web")" 666
  stop
done
for kind in file link; do
  socket; victim file; mkdir "$T/dir/sub"
  if [ $kind = file ]; then echo mine > "$T/dir/sub/web"; else ln -s "$T/root/new" "$T/dir/sub/web"; fi
  chown -hR netdata: "$T/dir"
  before=$(stat -c %i "$T/dir/sub/web"); ends
  check "a $kind is not removed" is "$(stat -c %i "$T/dir/sub/web")" "$before"
done
socket; victim web; ln -s "$T/root" "$T/dir/sub"; chown -hR netdata: "$T/dir"
ends
check "nothing is removed behind a link" untouched web
socket; mkdir "$T/disk"; ln -s "$T/disk" "$T/dir/sub"
check "start with a link of root" start
check "it answers" soon answers "$T/disk/web"
stop

echo "== the run directory in /tmp"
mv /run /run.kept; : > /run
for round in first second; do
  used
  (unset NETDATA_RUN_DIR; export DISABLE_TELEMETRY=1; exec /netdata -D -c "$T/etc/netdata.conf") > "$T/out" 2> "$T/err" & PID=$!
  check "$round start" soon test -S /tmp/netdata/netdata.pipe
  check "it belongs to netdata" is "$(owner /tmp/netdata)" netdata:netdata
  kill -TERM "$PID"; wait "$PID"; rm -f /tmp/netdata/netdata.pipe
done
rm -r /tmp/netdata; chmod 755 /srv; mkdir /tmp/netdata; chown somebody: /tmp/netdata; used
(unset NETDATA_RUN_DIR; export DISABLE_TELEMETRY=1; exec timeout 20 /netdata -D -c "$T/etc/netdata.conf") > "$T/out" 2>&1
check "one of somebody else is refused" grep -q "Cannot find or create a directory" "$T/out" "$T/log/daemon.log"
rm -r /tmp/netdata; rm /run; mv /run.kept /run

echo "== the log directory behind a link where a group can write, as in /var/log of Ubuntu"
groupadd --system syslog
for maker in root somebody; do
  fresh; mkdir -p "$T/var" "$T/disk"; [ $maker = root ] || victim file
  chown root:syslog "$T/var"; chmod 775 "$T/var"
  sed -i "s| log = .*| log = $T/var/netdata|" "$T/etc/netdata.conf"
  ln -s "$T/disk" "$T/var/netdata"; chown -h $maker: "$T/var/netdata"
  check "start" run
  if [ $maker = root ]; then
    check "a link of root is used" grep -q "started on pid" "$T/disk/daemon.log"
    check "the directory is given" is "$(owner "$T/disk") $(owner "$T/disk/daemon.log")" "netdata:netdata netdata:netdata"
  else
    check "a link of others is not" is "$(owner "$T/disk") $(ls "$T/disk" | wc -l)" "root:root 0"
  fi
done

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
