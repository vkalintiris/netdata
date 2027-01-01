#!/usr/bin/env bash
#
# SPDX-License-Identifier: GPL-3.0-or-later
#
# What nd-run and ndsudo do with the rights of root on macOS, which their other tests cannot show.
#
# usage, as root: as-root-macos.sh --disposable-machine /path/to/nd-run /path/to/ndsudo USER
#
# USER is an ordinary account, which calls ndsudo. The account that nd-run switches to (netdata, else nobody) becomes a
# member of 20 new groups, and a stand-in for chronyc comes and goes in /usr/local/bin and /opt/homebrew/bin. All of it
# is undone at the end, but this belongs into a virtual machine that nobody needs: for the time of the run programs there
# have wrong owners on purpose. It works with the bash 3.2 of the system. Exit code 0: all is as it should be.

set -uo pipefail
PATH=/usr/bin:/bin:/usr/sbin:/sbin

usage="usage: $0 --disposable-machine /path/to/nd-run /path/to/ndsudo USER"
[[ $# -eq 4 && "$1" == --disposable-machine && "$(uname)" == Darwin ]] || { echo "${usage}" >&2; exit 1; }
[[ "$(id -u)" -eq 0 ]] || { echo "must run as root" >&2; exit 1; }
nd_run=$2 built_ndsudo=$3 caller=$4
[[ -x "${nd_run}" && -x "${built_ndsudo}" ]] || { echo "${usage}" >&2; exit 1; }
caller_uid=$(id -u "${caller}") || exit 1
[[ "${caller_uid}" -ne 0 ]] || { echo "USER must not be root" >&2; exit 1; }
if id netdata >/dev/null 2>&1; then account=netdata; else account=nobody; fi

usr_program=/usr/local/bin/chronyc
brew_program=/opt/homebrew/bin/chronyc
for path in /bin/chronyc /sbin/chronyc /usr/bin/chronyc /usr/sbin/chronyc /usr/local/sbin/chronyc \
    /opt/homebrew/sbin/chronyc "${usr_program}" "${brew_program}"; do
    if [[ -e "${path}" || -L "${path}" ]]; then echo "'${path}' exists already" >&2; exit 1; fi
done

groups=() created_dirs=() image_device=
work=$(mktemp -d /Library/as-root-macos.XXXXXX) || exit 1
cleanup() {
    rm -f -- "${usr_program}" "${brew_program}"
    [[ -z "${image_device}" ]] || hdiutil detach -quiet -force "${image_device}"
    for ((i = ${#created_dirs[@]} - 1; i >= 0; i--)); do rmdir -- "${created_dirs[i]}"; done
    for ((i = 0; i < ${#groups[@]}; i++)); do dseditgroup -q -o delete "${groups[i]}" >/dev/null; done
    rm -rf -- "${work}"
}
trap cleanup EXIT
chmod 0755 "${work}"

failures=0
passed=0
ok() { passed=$((passed + 1)); echo "ok    $1"; }
fail() { failures=$((failures + 1)); printf 'FAIL  %s\n      %s\n' "$1" "$2"; }
equal() { if [[ "$2" == "$3" ]]; then ok "$1"; else fail "$1" "expected '$2', got '$3'"; fi; }
contains() { if [[ "$3" == *"$2"* ]]; then ok "$1"; else fail "$1" "no '$2' in: $3"; fi; }
lacks() { if [[ "$3" != *"$2"* ]]; then ok "$1"; else fail "$1" "'$2' in: $3"; fi; }
make_dir() {
    [[ -d "$1" ]] && return
    mkdir -m 0755 "$1" && created_dirs+=("$1")
}

echo "== nd-run, started by root"

# shellcheck disable=SC2016 # expanded by the shell that prints its own state
ids='ps -o uid=,ruid=,svuid=,rgid=,svgid= -p $$ | xargs'
uid=$(id -u "${account}")
gid=$(id -g "${account}")
equal "the command runs as ${account}" "${account}" "$("${nd_run}" id -un)"
equal "real, effective and saved identity" "${uid} ${uid} ${uid} ${gid} ${gid}" "$("${nd_run}" /bin/sh -c "${ids}")"

secret="${work}/secret"
echo secret > "${secret}"
chmod 0040 "${secret}"
chgrp wheel "${secret}"
equal "the groups of root are gone" "" "$("${nd_run}" /bin/cat "${secret}" 2>/dev/null)"
equal "the file reader has no rights of root" "NDFILE 1 13" \
    "$("${nd_run}" --file-reader read regular 0 "${secret}" 2>&1)"
equal "open files of the caller are closed" "" "$("${nd_run}" /bin/cat /dev/fd/7 2>/dev/null 7< "${secret}")"

# More than the 16 that the kernel keeps for a process.
unreadable=0
for n in 01 02 03 04 05 06 07 08 09 10 11 12 13 14 15 16 17 18 19 20; do
    group="ndroottest${n}"
    if ! dseditgroup -q -o create "${group}"; then fail "group ${group}" "cannot be created"; break; fi
    groups+=("${group}")
    echo "${n}" > "${work}/${group}"
    chgrp "${group}" "${work}/${group}"
    chmod 0040 "${work}/${group}"
    # macOS gives the number of a deleted group again, and remembers its members for a while
    dsmemberutil flushcache
    "${nd_run}" /bin/cat "${work}/${group}" >/dev/null 2>&1 || unreadable=$((unreadable + 1))
    dseditgroup -q -o edit -a "${account}" -t user "${group}"
done
equal "files of groups without the account cannot be read" 20 "${unreadable}"
dsmemberutil flushcache
readable=0
for ((i = 0; i < ${#groups[@]}; i++)); do
    "${nd_run}" /bin/cat "${work}/${groups[i]}" >/dev/null 2>&1 && readable=$((readable + 1))
done
equal "an account in more than 16 groups has all of them" 20 "${readable}"

environment=$(SECRET=x DYLD_FALLBACK_LIBRARY_PATH=/x "${nd_run}" /usr/bin/env)
lacks "the environment has nothing of the caller" SECRET "${environment}"
lacks "nor a variable of the loader" DYLD_ "${environment}"

echo "== ndsudo, setuid, started by ${caller}"

ndsudo="${work}/ndsudo"
cp "${built_ndsudo}" "${ndsudo}"
chown "root:$(id -gn "${caller}")" "${ndsudo}"
chmod 4750 "${ndsudo}"
make_dir /usr/local
make_dir /usr/local/bin
make_dir /opt
make_dir /opt/homebrew
make_dir /opt/homebrew/bin

# The stand-in says what it got. SIGPIPE is asked of a shell of its own, which inherits it.
good="${work}/good"
# shellcheck disable=SC2016
printf '%s\n' '#!/bin/sh' 'echo "RAN $*"' "echo \"ids \$(${ids})\"" 'echo "cwd $(/bin/pwd) umask $(umask)"' \
    'echo "files $(ulimit -Sn) $(ulimit -Hn) core $(ulimit -Hc)"' \
    'if [ -e /dev/fd/7 ]; then echo "fd 7 is open"; fi' \
    '/bin/sh -c "kill -PIPE \$\$; echo sigpipe is ignored"' '/usr/bin/env' > "${good}"
chmod 0755 "${good}"
install_program() { rm -f -- "${usr_program}" "${brew_program}"; install -o root -g wheel -m 0755 "${good}" "${usr_program}"; }
call() { output=$(cd / && sudo -u "${caller}" "${ndsudo}" "$@" 2>&1); code=$?; }
runs() { call chronyc-serverstats; equal "$1: exit code" 0 "${code}"; contains "$1: it runs" "RAN serverstats" "${output}"; }
refuses() {
    call chronyc-serverstats
    equal "$1: exit code" 4 "${code}"
    contains "$1: the reason" "$2" "${output}"
    lacks "$1: it does not run" RAN "${output}"
}

install_program
# shellcheck disable=SC2016
output=$(sudo -u "${caller}" /bin/sh -c 'cd /tmp; umask 000; ulimit -Sn 200; trap "" PIPE TERM HUP
    SECRET=x DYLD_FALLBACK_LIBRARY_PATH=/x exec "$0" chronyc-serverstats 7</etc/passwd' "${ndsudo}" 2>&1)
contains "the command gets its arguments" "RAN serverstats" "${output}"
contains "root in all identities" "ids 0 0 0 0 0" "${output}"
contains "fixed directory and umask" "cwd / umask 0022" "${output}"
contains "fixed limits" "files 1024 4096 core 0" "${output}"
lacks "no open files of the caller" "fd 7 is open" "${output}"
lacks "no ignored signals" "sigpipe is ignored" "${output}"
lacks "no variable of the caller" SECRET "${output}"
lacks "no variable of the loader" DYLD_ "${output}"

echo "== ndsudo, which programs it runs"

chown "${caller}" "${usr_program}"
refuses "a program of a user" "'${usr_program}' belongs to the user with id ${caller_uid}"
install_program; chmod g+w "${usr_program}"
refuses "a program that a group can write" "'${usr_program}' is writable by the group"
install_program; chmod o+w "${usr_program}"
refuses "a program that all can write" "'${usr_program}' is writable by everybody"
install_program; chmod +a "user:${caller} allow write" "${usr_program}"
refuses "a program with an access control list" "'${usr_program}' has an access control list"

install_program
mode=$(stat -f %Lp /usr/local/bin)
chmod o+w /usr/local/bin
refuses "a directory that all can write" "'/usr/local/bin' is writable by everybody"
chmod "${mode}" /usr/local/bin
chmod +a "user:${caller} allow add_file" /usr/local/bin
refuses "a directory with an access control list" "'/usr/local/bin' has an access control list"
chmod -a "user:${caller} allow add_file" /usr/local/bin
runs "the same program after that"

own="${work}/own"
mkdir -m 0755 "${own}"
install -o root -g wheel -m 0755 "${good}" "${own}/chronyc"
chown "${caller}" "${own}"
link_to() { rm -f -- "${usr_program}"; ln -s "$1" "${usr_program}"; }
link_to "${good}"
runs "a link of root to a program of root"
chown -h "${caller}" "${usr_program}"
refuses "a link of a user" "'${usr_program}' belongs to the user"
link_to "${own}/chronyc"
refuses "a link into a directory of a user" "'${own}' belongs to the user"
install_program
ln -s /bin/sh "${own}/sh"
{ echo "#!${own}/sh"; echo 'echo RAN'; } > "${usr_program}"
refuses "a script whose interpreter a user can change" "'${own}' belongs to the user"

# Homebrew: the directories and the programs belong to who installed it. The first case of M-D8.
install_program
install -o "${caller}" -m 0755 "${good}" "${brew_program}"
runs "a program of root before one of Homebrew"
rm -f -- "${usr_program}"
refuses "a program of Homebrew" "'${brew_program}' is there, but it is not run as root"
rm -f -- "${brew_program}"
call chronyc-serverstats
equal "no program: exit code" 4 "${code}"
equal "no program: the message" "chronyc : not available in PATH." "${output}"

image="${own}/image.dmg"
if sudo -u "${caller}" hdiutil create -quiet -size 5m -fs HFS+ -volname ndroottest "${image}" &&
    sudo -u "${caller}" hdiutil attach -quiet -nobrowse -owners on "${image}" && [[ -d /Volumes/ndroottest ]]; then
    image_device=/Volumes/ndroottest
    install -o root -g wheel -m 0755 "${good}" "${image_device}/chronyc"
    link_to "${image_device}/chronyc"
    refuses "a disk image that a user mounted" "is on a filesystem that a user mounted"
else
    echo "NOT SHOWN: ${caller} cannot mount a disk image in this session"
fi

echo "${passed} passed, ${failures} failed"
[[ "${failures}" -eq 0 ]]
