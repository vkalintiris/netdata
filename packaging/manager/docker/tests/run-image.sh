#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Checks an image of make-image.sh: how it starts, with which users and options, what it does with volumes, and how it stops.
#
# usage: run-image.sh IMAGE [CASE]...
#   OLD_IMAGE  an image of packaging/docker/, whose volumes the case 'upgrade' takes over. Without it, the case is skipped
#   SECCOMP    another seccomp profile, such as that of Docker without bpf()
#
# No container has a network, and none can load eBPF programs: seccomp.json refuses bpf().

set -u

image=${1:?usage: run-image.sh IMAGE [CASE]...}
shift
here=$(realpath "$(dirname "$0")")
name=nd-image-test-$$
tmp=$(mktemp -d "${TMPDIR:-/tmp}/nd-image-test.XXXXXX")
failed=0

cleanup() {
  docker rm -fv "${name}" "${name}-other" > /dev/null 2>&1
  docker volume rm "${name}-lib" "${name}-cache" "${name}-etc" "${name}-groups" > /dev/null 2>&1
  rm -rf "${tmp}"
}
trap cleanup EXIT
trap 'exit 1' INT TERM

printf '[plugins]\n    ebpf = no\n    ebpf-go = no\n' > "${tmp}/netdata.conf"
touch "${tmp}/opt-out"
cat > "${tmp}/stand-in" << 'EOF'
#!/bin/sh
[ "$1" = --release ] || exit 0
echo "given user=$4 groups= $(id -G "$4") / $(id -Gn "$4") telemetry=${DISABLE_TELEMETRY-unset} docker=${DOCKER_HOST-unset} prefix=${NETDATA_HOST_PREFIX-unset} root=$(stat -c %a /) blocked=$(sed -n "s/^SigBlk:.//p" /proc/self/status) arguments=$*"
EOF
chmod 0755 "${tmp}/stand-in"
common=(--network=none --memory=2g --memory-swap=2g --security-opt "seccomp=${SECCOMP:-${here}/../../tests/seccomp.json}")
config=(-v "${tmp}/netdata.conf:/etc/netdata/netdata.conf:ro" -v "${tmp}/opt-out:/etc/netdata/.opt-out-from-anonymous-statistics:ro")

# ---------------------------------------------------------------------------------------------------------------------
# Tools

report() { # NAME STATUS [DETAIL]
  if [ "$2" -eq 0 ]; then
    echo "ok   $1"
  else
    echo "FAIL $1${3:+ ($3)}"
    failed=$((failed + 1))
  fi
}
check() { # NAME COMMAND...
  local what=$1
  shift
  "$@" > "${tmp}/check" 2>&1
  report "${what}" $? "$(head -c 400 "${tmp}/check" | tr '\n' ' ')"
}
same() { # NAME EXPECTED GOT
  [ "$2" = "$3" ]
  report "$1" $? "wanted '$2', got '$3'"
}
fails() { ! "$@"; }

run() { # OPTION... -- [ARGUMENT]...: starts the container
  local options=() pids=(--pids-limit=2000)
  while [ "${1:---}" != -- ]; do
    [[ $1 != --pids-limit=* ]] || pids=()
    options+=("$1")
    shift
  done
  [ $# -eq 0 ] || shift
  docker rm -fv "${name}" > /dev/null 2>&1
  docker run -d --name "${name}" "${common[@]}" "${pids[@]}" "${options[@]}" "${image}" "$@" > "${tmp}/run" 2>&1 || cat "${tmp}/run"
}
inside() { docker exec -u 0 "${name}" "$@"; }
logs() { docker logs "${name}" 2>&1; }
logged() { logs | grep -qF -- "$1"; }
count() { logs | grep -cF -- "$1"; }
state() { docker inspect -f '{{.State.Status}} {{.State.ExitCode}}' "${name}"; }
answers() { inside curl -fsS -m 5 "http://localhost:${port:-19999}/api/v1/info"; }
up() { # waits for the Agent
  local end=$((SECONDS + 40))
  until answers > /dev/null 2>&1; do
    [ "$(state | cut -d' ' -f1)" = running ] && [ ${SECONDS} -lt ${end} ] || { echo "$(state): $(logs | tail -3)"; return 1; }
    sleep 0.3
  done
}
wait_for() { # SECONDS COMMAND...
  local end=$((SECONDS + $1))
  shift
  until "$@"; do
    [ ${SECONDS} -lt ${end} ] || return 1
    sleep 0.3
  done
}
owner() { inside stat -c %u:%g:%a "$1"; }
# The user ids of all processes but the first and those of this script.
users() {
  # shellcheck disable=SC2016
  inside bash -c 'for d in /proc/[0-9]*; do
    [ "${d#/proc/}" != 1 ] && [ "$(awk "/^NSsid/{print \$2}" "$d/status" 2> /dev/null)" != "$(awk "/^NSsid/{print \$2}" /proc/self/status)" ] &&
      awk "/^Uid/{print \$2 \"/\" \$3}" "$d/status" 2> /dev/null; done | sort -u | tr "\n" " "'
}
# What run.sh gives to nd-manager. A script is in its place, so this needs no Agent.
given() { # OPTION... -- [ARGUMENT]...
  local options=()
  while [ "${1:---}" != -- ]; do
    options+=("$1")
    shift
  done
  [ $# -eq 0 ] || shift
  docker run --rm "${common[@]}" --pids-limit=200 -v "${tmp}/stand-in:/usr/sbin/nd-manager:ro" "${options[@]}" "${image}" "$@" 2> /dev/null |
    grep '^given '
}
gives() { # NAME PATTERN OPTION... -- [ARGUMENT]...
  local what=$1 pattern=$2 got
  shift 2
  got=$(given "$@")
  grep -qE -- "${pattern}" <<< "${got}"
  report "${what}" $? "wanted '${pattern}', got '${got}'"
}
runs() { inside pgrep -f "plugins.d/$1" > /dev/null; }

# ---------------------------------------------------------------------------------------------------------------------
# The image itself, without the Agent

test_files() {
  local list
  list=$(docker run --rm --network=none --entrypoint sh "${image}" -c \
    'find / -xdev \( -path /proc -o -path /sys \) -prune -o -type f -perm /6000 -print | xargs -r dpkg -S > /dev/null 2>&1 || echo setuid
     getcap -r / 2> /dev/null | cut -d" " -f1 | xargs -r dpkg -S > /dev/null 2>&1 || echo file capabilities
     find /opt/netdata-release \( ! -user 0 -o ! -group 0 -o -perm /022 \) ! -type l
     find / -xdev \( -path /proc -o -path /sys \) -prune -o -type f -size +50M ! -path "/opt/netdata-release/*" ! -path "/opt/netdata-dem-runtime/*" -print
     [ -e /etc/netdata-manager/image ] || echo no marker
     [ ! -e /var/lib/netdata-manager ] || echo a store')
  same "no privileges on files, one copy of the release, which belongs to root" "" "${list}"
  list=$(docker history --no-trunc --human=false --format '{{.Size}}' "${image}" | awk '$1 > 300000000' | wc -l)
  same "one large layer" 1 "${list}"
  list=$(docker run --rm --network=none --entrypoint sh "${image}" -c \
    'for l in /usr/lib/netdata /usr/libexec/netdata /usr/share/netdata /usr/sbin/netdatacli /etc/netdata/orig; do [ -e "$l" ] || echo "$l"; done
     find /usr /etc /opt -xtype l -path "*netdata*"')
  same "the documented paths lead somewhere" "" "${list}"
}

test_commands() {
  local once=(docker run --rm "${common[@]}" --pids-limit=2000)
  "${once[@]}" "${image}" -W buildinfo > "${tmp}/out" 2>&1
  same "'docker run IMAGE -W buildinfo' ends well" 0 $?
  check "and prints it" grep -q "Installation Type.*oci" "${tmp}/out"
  "${once[@]}" "${image}" -V > "${tmp}/out" 2>&1
  same "so does -V" 0 $?
  check "with the version" grep -q "netdata v2" "${tmp}/out"
  "${once[@]}" --user 201:201 "${image}" -W buildinfo > "${tmp}/out" 2>&1
  same "without root too" 0 $?
  "${once[@]}" "${image}" -W set2 no such option > "${tmp}/out" 2>&1
  check "a wrong argument is an error" fails test $? = 0
  for command in "update" "add ebpf" "remove go" "rollback" "repair" "migrate"; do
    # shellcheck disable=SC2086
    "${once[@]}" --entrypoint /usr/sbin/nd-manager "${image}" ${command} > "${tmp}/out" 2>&1
    same "nd-manager ${command} is refused" 3 $?
    check "with what to do instead" grep -q "docker pull" "${tmp}/out"
  done
  "${once[@]}" --entrypoint /usr/sbin/netdata "${image}" update > "${tmp}/out" 2>&1
  same "also as 'netdata update'" 3 $?
  "${once[@]}" --entrypoint /usr/sbin/netdata "${image}" -W buildinfo > "${tmp}/out" 2>&1
  same "'netdata -W buildinfo' goes to the Agent" 0 $?
  printf '#!/bin/sh\nid -u\n' > "${tmp}/who"
  chmod 0755 "${tmp}/who"
  same "which is not root" 201 \
    "$("${once[@]}" -v "${tmp}/who:/opt/netdata-release/usr/sbin/netdata:ro" --entrypoint /usr/sbin/netdata "${image}" -W buildinfo 2>&1)"
  run "${config[@]}" --entrypoint /usr/sbin/netdata -- -D
  check "'netdata -D' in place of the entry point starts the Agent" up
  same "with nd-manager" nd-manager "$(inside cat /proc/1/comm)"
  same "which alone is root" "0 201/201 " "$(inside stat -c %u /proc/1) $(users)"
  # shellcheck disable=SC2016
  check "and with privileges for the plugins" wait_for 20 inside bash -c 'p=$(pgrep -f plugins.d/go.d.plugin | head -1); grep -q "^CapEff:.*[1-9a-f]" "/proc/$p/status"'
  docker stop "${name}" > /dev/null
  same "it ends well" "exited 0" "$(state)"
}

# ---------------------------------------------------------------------------------------------------------------------
# Users and capabilities

warning="WARNING: it lacks these capabilities"

test_default() {
  local began
  run "${config[@]}" --
  check "it starts" up
  check "with plugins" wait_for 20 runs go.d.plugin
  same "nothing but nd-manager is root" "201/201 " "$(users)"
  same "without the warning about the user" 0 "$(count "${warning}")"
  check "netdatacli works" inside netdatacli ping
  check "edit-config finds the files" inside sh -c 'cd /etc/netdata && EDITOR=true ./edit-config go.d.conf && test -s go.d.conf'
  same "nothing that is not installed is in the log" 0 "$(count ebpf.plugin)"
  same "all logs go to Docker" 0 "$(count 'Falling back to stderr')"
  same "in pipes that belong to the Agent" "201 201" "$(inside stat -L -c %u /proc/1/fd/1 /proc/1/fd/2 | xargs)"
  same "and /dev/null does not" "0:0:666" "$(owner /dev/null)"
  began=${SECONDS}
  docker stop "${name}" > /dev/null
  check "docker stop does not have to kill it" test $((SECONDS - began)) -lt 10
  same "it ends well" "exited 0" "$(state)"
  check "after the Agent has saved everything" logged "NETDATA SHUTDOWN"
  # As if there had been a volume before.
  echo other > "${tmp}/hostname"
  docker cp -q "${tmp}/hostname" "${name}:/etc/netdata/.container-hostname"
  docker start "${name}" > /dev/null
  check "it starts again" up
  check "without the name of another container" fails inside test -e /etc/netdata/.container-hostname
  docker rm -f "${name}" > /dev/null
}

test_user() {
  local user
  for user in 201:201 1234567:0; do
    run "${config[@]}" --user "${user}" --
    check "--user ${user}: it starts" up
    check "--user ${user}: with plugins" wait_for 20 runs go.d.plugin
    same "--user ${user}: all of it is this user" "${user%:*}/${user%:*} " "$(users)"
    same "--user ${user}: one warning" 1 "$(count "${warning}")"
    check "--user ${user}: the state is written" wait_for 20 inside test -s /var/lib/netdata/registry/netdata.public.unique.id
    docker stop "${name}" > /dev/null
    same "--user ${user}: it ends well" "exited 0" "$(state)"
  done
  run "${config[@]}" --user 1234567:1234567 --
  check "a user that cannot write the state is told so" wait_for 20 logged "cannot write to '/var/lib/netdata'"
}

test_capabilities() {
  run "${config[@]}" --cap-drop=ALL --
  docker wait "${name}" > /dev/null
  same "root without capabilities is refused" "exited 1" "$(state)"
  check "and told what to do" logged "or start the container as another user"
  run "${config[@]}" --cap-drop=ALL --cap-add=SETUID --cap-add=SETGID --
  check "SETUID and SETGID are enough to start" up
  same "then all of it is the user of the Agent" "201/201 " "$(users)"
  same "also nd-manager" "201" "$(inside stat -c %u /proc/1)"
  same "and there is one warning" 1 "$(count "${warning}")"
  run "${config[@]}" --cap-drop=ALL --cap-add=SETUID --cap-add=SETGID --cap-add=KILL --cap-add=SETPCAP --
  check "with KILL and SETPCAP" up
  same "nd-manager stays root" "0" "$(inside stat -c %u /proc/1)"
  same "and there is no warning" 0 "$(count "${warning}")"
  run "${config[@]}" --security-opt no-new-privileges --
  check "no-new-privileges changes nothing" up
  same "of the users" "201/201 " "$(users)"
  # shellcheck disable=SC2016
  check "nor of the capabilities" wait_for 20 inside bash -c 'p=$(pgrep -f plugins.d/go.d.plugin | head -1); grep -q "^CapEff:.*[1-9a-f]" "/proc/$p/status"'
}

test_dac_read_search() {
  run "${config[@]}" --cap-add DAC_READ_SEARCH --
  check "with DAC_READ_SEARCH: it starts" up
  check "with DAC_READ_SEARCH: no plugin gets more in its place" fails logged "dac_override"
  # shellcheck disable=SC2016
  check "with DAC_READ_SEARCH: go.d.plugin has it" wait_for 20 inside bash -c 'p=$(pgrep -f plugins.d/go.d.plugin | head -1); grep -q "^CapEff:.*4$" "/proc/$p/status"'
}

test_docker_usr() {
  run "${config[@]}" -e DOCKER_USR=root --
  check "DOCKER_USR=root starts" up
  same "as netdata" "201/201 " "$(users)"
  check "with a warning" logged "WARNING: DOCKER_USR is 'root', but the Agent does not run as root any more. It runs as 'netdata'."
  run "${config[@]}" -e DOCKER_USR=nobody -v "${name}-lib:/var/lib/netdata" --
  check "DOCKER_USR=nobody starts" up
  same "as nobody" "65534/65534 " "$(users)"
  same "who gets the files of netdata" 65534 "$(owner /var/lib/netdata/registry | cut -d: -f1)"
  docker rm -fv "${name}" > /dev/null
  docker volume rm "${name}-lib" > /dev/null
  run "${config[@]}" -e DOCKER_USR=nosuchuser --
  docker wait "${name}" > /dev/null
  check "an unknown user is an error" logged nosuchuser
}

# ---------------------------------------------------------------------------------------------------------------------
# Files

test_volumes() {
  # What an earlier image, or somebody who controls the volume, could have left there.
  docker run --rm --network=none -v "${name}-lib:/lib" -v "${name}-cache:/cache" --entrypoint sh "${image}" -c '
    mkdir -p /lib/traps/job && echo x > /lib/traps/job/journal && chmod -R go= /lib/traps
    ln -s /etc/shadow /lib/shadow && ln -s /etc /cache/etc
    echo x > /lib/first && ln /lib/first /lib/second
    echo x > /cache/theirs && chown 1000:1000 /cache /cache/theirs && chmod 0755 /cache
    chown 201 /lib'
  run "${config[@]}" -v "${name}-lib:/var/lib/netdata" -v "${name}-cache:/var/cache/netdata" -v /var/lib/netdata/mounted --
  check "it starts with files of root in the volumes" up
  same "they belong to the Agent now" "201:0:600" "$(owner /var/lib/netdata/traps/job/journal)"
  check "the log says so" logged "files and directories in '/var/lib/netdata'"
  # The Agent itself then changes the group.
  same "a user of the host does not keep the Agent out" "201 201" \
    "$(owner /var/cache/netdata | cut -d: -f1) $(owner /var/cache/netdata/theirs | cut -d: -f1)"
  same "a link gives nothing away" "0" "$(owner /etc/shadow | cut -d: -f1)$(owner /etc | cut -d: -f1 | tr -d 0)"
  same "nor does a second name" "0" "$(owner /var/lib/netdata/first | cut -d: -f1)"
  same "nor is what is mounted there taken" 0 "$(owner /var/lib/netdata/mounted | cut -d: -f1)"
  docker rm -f "${name}" > /dev/null
  docker volume rm "${name}-lib" "${name}-cache" > /dev/null
}

test_etc() {
  run -e DISABLE_TELEMETRY=1 -v "${name}-etc:/etc/netdata" -v "${tmp}/netdata.conf:/etc/netdata/netdata.conf:ro" --hostname first --
  check "a volume for /etc/netdata" up
  check "gets the stock files" inside test -x /etc/netdata/edit-config -a -f /etc/netdata/.install-type -a -d /etc/netdata/go.d
  same "and the name of the container" first "$(inside cat /etc/netdata/.container-hostname)"
  inside sh -c 'echo mine > /etc/netdata/go.d.conf; echo mine > /etc/netdata/.install-type'
  run -e DISABLE_TELEMETRY=1 -v "${name}-etc:/etc/netdata" -v "${tmp}/netdata.conf:/etc/netdata/netdata.conf:ro" --
  up > /dev/null
  same "a second start changes no file" "mine mine" "$(inside sh -c 'echo $(cat /etc/netdata/go.d.conf /etc/netdata/.install-type)')"
  docker rm -f "${name}" > /dev/null

  mkdir -m 0700 "${tmp}/etc"
  cp "${tmp}/netdata.conf" "${tmp}/etc/"
  chmod 0755 "${tmp}/etc"
  run -e DISABLE_TELEMETRY=1 -v "${tmp}/etc:/etc/netdata:ro" --
  check "a read-only /etc/netdata starts" up
  check "with a warning" logged "Cannot copy all of the stock configuration"
  docker rm -f "${name}" > /dev/null
  gives "and still without telemetry" "telemetry=1 " -e DISABLE_TELEMETRY=1 -v "${tmp}/etc:/etc/netdata:ro" --
  # shellcheck disable=SC2016
  gives "the root directory can be read by all" "root=705 " --entrypoint sh -- -c 'chmod 0700 /; exec run.sh'
}

# Others than root can change the directory, and root must not follow their links.
test_links() {
  local who
  for who in 201:201:0755 1000:1000:0755 0:201:0775; do
    docker volume rm "${name}-etc" > /dev/null 2>&1
    # In the same container as run.sh, so that what the links lead to is there afterwards.
    # shellcheck disable=SC2016
    docker run --rm "${common[@]}" --pids-limit=200 -e DISABLE_TELEMETRY=1 -v "${name}-etc:/etc/netdata" \
      -v "${tmp}/stand-in:/usr/sbin/nd-manager:ro" --hostname first --entrypoint bash "${image}" -c '
        IFS=: read -r uid gid mode <<< "$1"
        rm -rf /etc/netdata/* /etc/netdata/.[^.]*
        mkdir -m 0750 /srv/prey && echo old > /srv/prey/file && chmod 0600 /srv/prey/file
        ln -s /srv/prey/file /etc/netdata/.container-hostname
        ln -s /srv/prey/new /etc/netdata/.opt-out-from-anonymous-statistics
        ln -s /srv/prey /etc/netdata/go.d
        ln -s /srv/prey/other /etc/netdata/edit-config
        chown -h "$uid:$gid" /etc/netdata/* /etc/netdata/.[^.]* /etc/netdata && chmod "$mode" /etc/netdata
        run.sh
        echo "prey $(cat /srv/prey/file) $(stat -c %u:%a /srv/prey /srv/prey/file | xargs) $(ls -A /srv/prey | xargs)"
        echo "name $(cat /etc/netdata/.container-hostname) $(ls -d /etc/netdata/health.d)"
        # What the image of before left there.
        rm -f /etc/netdata/.container-hostname && echo root > /etc/netdata/.container-hostname
        run.sh
        echo "again $(cat /etc/netdata/.container-hostname)"' - "${who}" > "${tmp}/out" 2>&1
    same "/etc/netdata of ${who}: links lead root nowhere" "prey old 0:750 0:600 file" "$(grep '^prey' "${tmp}/out")"
    same "/etc/netdata of ${who}: and the files are written" "name first /etc/netdata/health.d" "$(grep '^name' "${tmp}/out")"
    same "/etc/netdata of ${who}: also over one of root" "again first" "$(grep '^again' "${tmp}/out")"
  done
  docker volume rm "${name}-etc" > /dev/null
}

# The settings are for the Agent, which is never root.
settings() { # SCRIPT: makes the volume for /etc/netdata, with both files as only root can read them, and changes it
  docker rm -fv "${name}" > /dev/null 2>&1
  docker volume rm "${name}-etc" > /dev/null 2>&1
  docker run --rm --network=none -v "${name}-etc:/etc/netdata" --entrypoint sh "${image}" -ec '
    cd /etc/netdata && touch .opt-out-from-anonymous-statistics
    printf "[plugins]\n ebpf = no\n ebpf-go = no\n[web]\n bind to = 127.0.0.1\n[db]\n storage tiers = 5\n" > netdata.conf
    printf "[11111111-2222-3333-4444-555555555555]\n enabled = yes\n" > stream.conf
    chown 0:0 . netdata.conf stream.conf && chmod 0600 netdata.conf stream.conf && chmod 0755 .
    eval "$1"' - "$1"
}
# Where the dashboard listens: 0100007F is 127.0.0.1.
# shellcheck disable=SC2016
listens() { inside awk '$4 == "0A" && $2 ~ /:4E1F$/ {print $2}' /proc/net/tcp /proc/net/tcp6 | xargs; }
in_force() { # NAME
  check "$1: it starts" up
  same "$1: the dashboard listens where it should, and nowhere else" "0100007F:4E1F" "$(listens)"
  inside curl -fsS http://localhost:19999/netdata.conf > "${tmp}/out"
  check "$1: the settings of netdata.conf count" grep -q '^[[:space:]]*storage tiers = 5$' "${tmp}/out"
  check "$1: and those of stream.conf" grep -qE '^[[:space:]]*#? ?profile = parent$' "${tmp}/out"
}
refused() { # NAME REASON
  # shellcheck disable=SC2016
  wait_for 20 sh -c '[ "$(docker inspect -f "{{.State.Status}}" "$0")" = exited ]' "${name}"
  same "$1: it does not start" "exited 1" "$(state)"
  check "$1: and says why" logged "$2"
  check "$1: the Agent was never there" fails logged "NETDATA STARTUP"
}

test_settings() {
  local volume=(-v "${name}-etc:/etc/netdata") locked=(-v "${name}-etc:/etc/netdata:ro")
  settings ''
  run "${volume[@]}" --
  in_force "mode 0600"
  check "mode 0600: the log has the line that a refused Agent must not have" logged "NETDATA STARTUP"
  same "mode 0600: the group of the Agent may read them now" "0:201:640 0:201:640 0:0:755" \
    "$(owner /etc/netdata/netdata.conf) $(owner /etc/netdata/stream.conf) $(owner /etc/netdata)"
  check "mode 0600: the log says so" logged "could not read '/etc/netdata/stream.conf'"
  settings 'chmod 0700 .'
  run "${volume[@]}" --
  in_force "a directory of mode 0700"
  same "a directory of mode 0700: the Agent may enter it now" "0:201:750" "$(owner /etc/netdata)"

  # A directory of the host.
  settings 'chown -R 1000:1000 . && chmod 0700 .'
  run "${volume[@]}" --
  in_force "files of another user"
  same "files of another user: stay theirs" "1000:201:640 1000:201:640 1000:201:750" \
    "$(owner /etc/netdata/netdata.conf) $(owner /etc/netdata/stream.conf) $(owner /etc/netdata)"
  settings 'chown 1000:1000 . && chown 1001:1001 netdata.conf'
  run "${volume[@]}" --
  refused "files of another user in the directory of a third" "the one with the number 1000 can change a directory above it"

  settings ''
  run "${locked[@]}" --
  refused "read-only" "cannot read '/etc/netdata/netdata.conf': nd-manager cannot change it: Read-only file system"
  settings 'chmod 0700 .'
  run "${locked[@]}" --
  refused "a read-only directory of mode 0700" "Read-only file system"
  settings 'chmod 0644 netdata.conf stream.conf'
  run "${locked[@]}" --
  in_force "read-only, but for all to read"

  settings 'chgrp 4321 stream.conf && chmod 0640 stream.conf'
  run "${volume[@]}" --
  refused "another group has access" "the group with the number 4321 has access to it"
  same "another group has access: and keeps it" "0:4321:640" \
    "$(docker run --rm --network=none "${volume[@]}" --entrypoint stat "${image}" -c %u:%g:%a /etc/netdata/stream.conf)"
  run "${volume[@]}" -e PGID=4321 --
  in_force "the Agent is in that group"

  # As Kubernetes mounts files.
  settings 'mkdir ..1 && mv netdata.conf stream.conf ..1/ && ln -s ..1 ..data && ln -s ..data/netdata.conf ..data/stream.conf . && chmod 0644 ..1/*'
  run "${volume[@]}" --
  in_force "links"
  settings 'mkdir ..1 && mv netdata.conf stream.conf ..1/ && ln -s ..1 ..data && ln -s ..data/netdata.conf ..data/stream.conf .'
  run "${volume[@]}" --
  refused "links to what only root can read" "it is a link"

  settings ''
  run "${volume[@]}" --user 201:201 --
  check "without root, as in the image of before: it starts" up
  check "without root: with a warning" logged "The Agent ignores the settings in it"
  settings 'mv netdata.conf other.conf'
  run "${volume[@]}" -- -c /etc/netdata/other.conf
  in_force "another file"
  docker rm -f "${name}" > /dev/null
  docker volume rm "${name}-etc" > /dev/null
}

test_telemetry() {
  local setting
  for setting in DISABLE_TELEMETRY=1 DO_NOT_TRACK=1; do
    run -v "${tmp}/netdata.conf:/etc/netdata/netdata.conf:ro" -e "${setting}" --
    up > /dev/null
    check "${setting} writes the file" inside test -f /etc/netdata/.opt-out-from-anonymous-statistics
    gives "${setting} reaches nd-manager" "telemetry=1 " -e "${setting}" --
  done
  run -v "${tmp}/netdata.conf:/etc/netdata/netdata.conf:ro" -e DISABLE_TELEMETRY=1 --user 201:201 --
  check "DISABLE_TELEMETRY=1 also starts without root" up
  gives "and reaches nd-manager" "telemetry=1 " -e DISABLE_TELEMETRY=1 --user 201:201 --
}

test_read_only() {
  run "${config[@]}" --read-only --tmpfs /run --tmpfs /tmp -v /var/lib/netdata -v /var/cache/netdata --
  check "a read-only root file system starts" up
  same "nothing but nd-manager is root" "201/201 " "$(users)"
  check "with plugins" wait_for 20 runs go.d.plugin
}

# ---------------------------------------------------------------------------------------------------------------------
# Options of the image

test_port() {
  local port=12345
  run "${config[@]}" -e NETDATA_LISTENER_PORT=12345 --
  check "NETDATA_LISTENER_PORT" up
  check "the health check looks there" inside health.sh
  check "and with NETDATA_HEALTHCHECK_TARGET=cli" docker exec -e NETDATA_HEALTHCHECK_TARGET=cli "${name}" health.sh
  check "it fails where nothing answers" fails docker exec -e NETDATA_HEALTHCHECK_TARGET=http://localhost:1/ "${name}" health.sh
  run "${config[@]}" --health-interval=2s -e NETDATA_LISTENER_PORT=12345 --
  # shellcheck disable=SC2016
  check "Docker calls the container healthy" wait_for 40 sh -c '[ "$(docker inspect -f "{{.State.Health.Status}}" "$0")" = healthy ]' "${name}"
  run "${config[@]}" --entrypoint sleep -- 60
  check "without an Agent both targets fail" fails inside health.sh
  check "also cli" fails docker exec -e NETDATA_HEALTHCHECK_TARGET=cli "${name}" health.sh
}

test_socket() {
  # Nothing listens there: only its group matters.
  docker run --rm --network=none -v "${tmp}:/tmp/s" --entrypoint python3 "${image}" -c \
    'import os, socket; s = socket.socket(socket.AF_UNIX); s.bind("/tmp/s/docker.sock"); os.chown("/tmp/s/docker.sock", 0, 4321); os.chmod("/tmp/s/docker.sock", 0o660)'
  run "${config[@]}" -v "${tmp}/docker.sock:/var/run/docker.sock" --
  up > /dev/null
  check "the Agent is in the group of the Docker socket" sh -c 'docker exec -u 0 "$0" id -Gn netdata | grep -qw docker' "${name}"
  # shellcheck disable=SC2016
  check "so are the plugins" wait_for 20 inside bash -c 'p=$(pgrep -f plugins.d/go.d.plugin | head -1); grep -q "^Groups:.*\b4321\b" "/proc/$p/status"'
  gives "and the address is known" "docker=unix:///var/run/docker.sock " -v "${tmp}/docker.sock:/var/run/docker.sock" --
  docker restart -t 10 "${name}" > /dev/null
  check "a restart of the container works" up
  docker run --rm --network=none -v "${tmp}:/tmp/s" --entrypoint rm "${image}" /tmp/s/docker.sock
}

test_groups() {
  # Nothing listens there, and nothing is a device: only the groups matter.
  docker run --rm --network=none -v "${name}-groups:/g" --entrypoint python3 "${image}" -c '
import os, socket
socket.socket(socket.AF_UNIX).bind("/g/balena.sock")
os.mkdir("/g/pve")
open("/g/nvidiactl", "w").close()
for name, gid in ("balena.sock", 4322), ("pve", 4323), ("nvidiactl", 4324):
    os.chown("/g/" + name, 0, gid)'
  # A link, because Docker mounts only the whole volume.
  # shellcheck disable=SC2016
  local with=(-v "${name}-groups:/g:ro" --entrypoint sh) link='ln -s "$1" "$2" && exec run.sh'
  gives "no other groups by default" "groups= 201 / netdata telemetry=.* docker=unset " --
  gives "the group of the socket of balena" " 4322 / .* docker=unix:///var/run/balena-engine.sock " \
    "${with[@]}" -- -c "${link}" - /g/balena.sock /var/run/balena.sock
  gives "the group of the configuration of Proxmox" " 4323 / .*proxmox-etc-pve" \
    "${with[@]}" -- -c "mkdir -p /host/etc && ${link}" - /g/pve /host/etc/pve
  gives "the group of the NVIDIA device" " 4324 / .*nvidia-dev" "${with[@]}" -- -c "${link}" - /g/nvidiactl /dev/nvidiactl
  gives "PGID without a socket" " 4325 / .*docker .* docker=unset " -e PGID=4325 --
  docker volume rm "${name}-groups" > /dev/null
}

stops_early() { # NAME SECONDS: nobody has to kill it
  docker stop -t "$2" "${name}" > /dev/null
  check "docker stop $1: $(state)" fails test "$(state)" = "exited 137"
}

# 'docker stop' before the Agent runs.
test_early_stop() {
  local delay
  # An Agent that is starting looks at a signal after up to 14 s, so these only show that none is lost.
  for delay in 0 0.05 0.1 0.2 0.4; do
    run "${config[@]}" --
    sleep "${delay}"
    stops_early "after ${delay} s" 30
  done
  gives "nd-manager gets the signals that come before it is ready" "blocked=0*4006 " --
  # shellcheck disable=SC2016
  run "${config[@]}" --entrypoint env -- --block-signal=TERM sh -c 'kill -TERM $$; exec nd-manager --release /opt/netdata-release -D'
  wait_for 5 sh -c '[ "$(docker inspect -f "{{.State.Status}}" "$0")" = exited ]' "${name}"
  same "and then it ends" "exited 0" "$(state)"
  check "without an Agent" fails logged "NETDATA STARTUP"
  printf '#!/bin/sh\necho "it hangs" && exec sleep 100\n' > "${tmp}/hangs"
  chmod 0755 "${tmp}/hangs"
  run "${config[@]}" -v "${tmp}/hangs:/usr/bin/apt-get:ro" -e NETDATA_EXTRA_DEB_PACKAGES=nd-extra --
  wait_for 10 logged "it hangs"
  stops_early "during apt-get" 5
  run "${config[@]}" -v "${tmp}/hangs:/usr/sbin/nd-manager:ro" --
  wait_for 10 logged "it hangs"
  stops_early "while files are taken over" 5
}

test_packages() {
  mkdir -p "${tmp}/repo" "${tmp}/none"
  docker run --rm --network=none -v "${tmp}/repo:/repo" --entrypoint bash "${image}" -ec '
    mkdir -p /b/DEBIAN /b/usr/bin && echo "echo extra" > /b/usr/bin/nd-extra && chmod 755 /b/usr/bin/nd-extra
    printf "Package: nd-extra\nVersion: 1\nArchitecture: all\nMaintainer: none <none@example.com>\nDescription: test\n" > /b/DEBIAN/control
    dpkg-deb --root-owner-group -b /b /repo/nd-extra.deb > /dev/null
    { dpkg-deb -f /repo/nd-extra.deb; echo "Filename: ./nd-extra.deb"; echo "Size: $(stat -c %s /repo/nd-extra.deb)"; echo "SHA256: $(sha256sum /repo/nd-extra.deb | cut -d" " -f1)"; } > /repo/Packages
    echo "deb [trusted=yes] file:/repo ./" > /repo/test.list; chmod -R a+rX /repo'
  run "${config[@]}" -v "${tmp}/repo:/repo:ro" -v "${tmp}/none:/etc/apt/sources.list.d:ro" -v "${tmp}/repo/test.list:/etc/apt/sources.list:ro" \
    -e NETDATA_EXTRA_DEB_PACKAGES=nd-extra --
  check "NETDATA_EXTRA_DEB_PACKAGES starts" up
  same "with the package" extra "$(inside sh /usr/bin/nd-extra)"
  run "${config[@]}" -e NETDATA_EXTRA_DEB_PACKAGES=nd-extra --
  check "a package that cannot be had does not stop it" up
  docker run --rm --network=none -v "${tmp}:/t" --entrypoint sh "${image}" -c 'rm -rf /t/repo'
}

test_prefix() {
  gives "with the host mounted, the plugins look there" "prefix=/host " -v /proc:/host/proc:ro -v /sys:/host/sys:ro --
  gives "an argument can name another place" "prefix=/other .* -s /other$" -v /proc:/other/proc:ro -v /sys:/other/sys:ro -- -s /other
  gives "half of it is nothing" "prefix=unset " -v /proc:/host/proc:ro --
  gives "nor is a variable from outside" "prefix=unset " -e NETDATA_HOST_PREFIX=/host --
}

test_pids() {
  # The Agent itself has up to 170 threads, and ends if it cannot start one of its own.
  run "${config[@]}" --pids-limit=200 --
  sleep 25
  same "with too few processes it runs on" running "$(state | cut -d' ' -f1)"
  # Commands need a process too.
  docker update --pids-limit=2000 "${name}" > /dev/null
  same "nothing but nd-manager is root" "201/201 " "$(users)"
  docker stop "${name}" > /dev/null
  check "and stops" fails test "$(state)" = "exited 137"
}

test_other_namespace() {
  docker run -d --name "${name}-other" --network=none --memory=64m --pids-limit=10 --entrypoint sleep "${image}" 300 > /dev/null
  run "${config[@]}" --pid "container:${name}-other" --
  check "it need not be process 1" up
  docker stop "${name}" > /dev/null
  check "it stops" fails test "$(state)" = "exited 137"
  same "and leaves nothing behind" 1 "$(docker top "${name}-other" | tail -n +2 | wc -l)"
  docker rm -f "${name}-other" > /dev/null
}

# ---------------------------------------------------------------------------------------------------------------------
# The volumes of the image of packaging/docker/

first_entry() { inside curl -s "http://localhost:19999/api/v1/chart?chart=system.load" | jq -e .first_entry 2> /dev/null; }

test_upgrade() {
  local volumes=(-v "${name}-etc:/etc/netdata" -v "${name}-lib:/var/lib/netdata" -v "${name}-cache:/var/cache/netdata")
  local new=${image} guid before first history
  history='http://localhost:19999/api/v1/data?chart=system.load&format=json&points=5&after='
  [ -n "${OLD_IMAGE:-}" ] || { echo "skip upgrade: no OLD_IMAGE"; return; }
  docker run --rm --network=none "${volumes[@]}" -v "${tmp}/netdata.conf:/src/netdata.conf:ro" --entrypoint sh "${OLD_IMAGE}" -c '
    cp /src/netdata.conf /etc/netdata/ && touch /etc/netdata/.opt-out-from-anonymous-statistics
    mkdir -p /etc/netdata/health.d && printf "template: mine\n on: system.load\n lookup: average -1m of load1\n units: load\n every: 10s\n warn: \$this > 100000\n info: mine\n" > /etc/netdata/health.d/mine.conf'
  image=${OLD_IMAGE}
  run "${volumes[@]}" --
  check "upgrade: the old image runs" up
  sleep 25
  guid=$(inside cat /var/lib/netdata/registry/netdata.public.unique.id)
  # As a trap job of the setuid go.d.plugin leaves it, and as claiming does.
  inside sh -c 'mkdir -p /var/log/netdata/traps/job /var/lib/netdata/traps/job; echo x > /var/lib/netdata/traps/job/journal; chmod -R go= /var/lib/netdata/traps
    printf "[global]\nurl = https://app.example.com\ntoken = t\n" > /var/lib/netdata/cloud.d/cloud.conf; chown netdata:netdata /var/lib/netdata/cloud.d/cloud.conf; chmod 640 /var/lib/netdata/cloud.d/cloud.conf'
  before=$(inside date +%s)
  docker stop "${name}" > /dev/null
  image=${new}
  run "${volumes[@]}" --
  check "upgrade: the new image runs" up
  same "upgrade: it is the same node" "${guid}" "$(inside cat /var/lib/netdata/registry/netdata.public.unique.id)"
  # The chart is there with its first new value.
  wait_for 20 first_entry > /dev/null
  first=$(first_entry)
  check "upgrade: with its history" test "${first:-0}" -gt 0 -a "${first:-0}" -lt "${before}"
  same "upgrade: and values in it" true "$(inside curl -s "${history}$((before - 15))&before=$((before - 5))" | jq '[.data[][1] | numbers] | length > 0')"
  check "upgrade: and its alerts" wait_for 40 sh -c 'docker exec "$0" curl -s "http://localhost:19999/api/v1/alarms?all" | jq -e ".alarms | keys | any(endswith(\".mine\"))"' "${name}"
  same "upgrade: the journal of root belongs to the Agent" "201" "$(owner /var/lib/netdata/traps/job/journal | cut -d: -f1)"
  same "upgrade: the claim is read" 201 "$(owner /var/lib/netdata/cloud.d/cloud.conf | cut -d: -f1)"
  same "upgrade: nothing in the state is left to root" "" "$(inside find /var/lib/netdata /var/cache/netdata -user 0)"
  docker rm -f "${name}" > /dev/null
  image=${OLD_IMAGE}
  run "${volumes[@]}" --
  check "upgrade: and back to the old image" up
  same "upgrade: still the same node" "${guid}" "$(inside cat /var/lib/netdata/registry/netdata.public.unique.id)"
  image=${new}
  docker rm -f "${name}" > /dev/null
}

cases=("$@")
[ ${#cases[@]} -gt 0 ] || cases=(files commands default user capabilities dac_read_search docker_usr volumes etc links settings telemetry
  read_only port socket groups packages prefix early_stop pids other_namespace upgrade)
for case in "${cases[@]}"; do
  echo "# ${case}"
  "test_${case}"
done
echo "${failed} failed"
[ "${failed}" -eq 0 ]
