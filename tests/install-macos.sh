#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Installs, updates, crashes, stops and removes the agent on a macOS machine, and checks what users rely on.
#
#   sudo tests/install-macos.sh --disposable-machine PHASE
#
# It makes accounts, services and files as the installer does, kills the agent and deletes its data. So it runs only in a
# virtual machine that is thrown away afterwards, and only with --disposable-machine. Each check is one line on stdout,
# PASS, FAIL or SKIP; all else goes to stderr: each command that changes the system, before it runs, and its errors.
# The exit code is 0 when no check failed.
#
# On a machine without developer tools and without Homebrew:
#   run TREE.tar   The installer runs in full, but takes the files of TREE.tar instead of a build. To make the archive:
#                  configure for the prefix /usr/local/netdata, `DESTDIR=stage cmake --install build`,
#                  `tar -C stage --no-xattrs --no-mac-metadata -cf TREE.tar usr/local/netdata` (with no
#                  directory above it: its rights would go to the one of the system). Ends with a running agent.
#   switch C.tar RUST.tar
#                  From the C agent to the Rust one, an update with netdata-updater.sh, and back to C, with archives made in
#                  the same way instead of builds. Ends with a running C agent.
#   after-reboot   After a restart of the machine that followed `run`, `switch` or `build`.
#   remove         The uninstaller.
#
# On a machine with the tools of packaging/installer/methods/macos.md, Go and Rust:
#   build          From the C agent to the Rust one, an update with netdata-updater.sh, and back to C. Builds four
#                  times. Then after-reboot and remove. JOBS (2) is the number of build jobs; the Rust programs are built
#                  without LTO, to save memory.
#
# With CLOUD_TLS=1, `run` also tries to claim with a token that does not exist, to see that Cloud's certificate is trusted.
# That is the only request to Netdata Cloud; no account is involved. Without it the check is skipped.
#
# The tools of the user who calls must be found as root too:
#   sudo env PATH="$PATH" RUSTUP_HOME="$HOME/.rustup" tests/install-macos.sh --disposable-machine build
#
# For Bash 3.2, which macOS has.
# shellcheck disable=SC2329 # many functions are called by the names that check and wait_for get

set -uo pipefail

SOURCE=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P) || exit 2
PREFIX=/usr/local/netdata
PLUGINS=$PREFIX/usr/libexec/netdata/plugins.d
CONFIG=$PREFIX/etc/netdata
LIB=$PREFIX/var/lib/netdata
SERVICE=system/com.github.netdata
PLIST=/Library/LaunchDaemons/com.github.netdata.plist
STATE=/var/root/netdata-install-test # outlives a reboot, unlike /tmp
API=http://127.0.0.1:19999
SETUID_PROGRAMS='apps.plugin go.d.plugin macos-logs.plugin ndsudo network-viewer.plugin'

RED='\033[0;31m'
YELLOW='\033[1;33m'
GRAY='\033[0;90m'
NC='\033[0m'

passed=0
failed=0
stage=

# ----------------------------------------------------------------------------------------------------------------------
# Commands and results

run() {
    printf >&2 '%b%s >%b %b' "$GRAY" "$(pwd)" "$NC" "$YELLOW"
    printf >&2 '%q ' "$@"
    printf >&2 '%b\n' "$NC"
    local code=0
    "$@" >&2 || code=$?
    if [ "$code" -ne 0 ]; then
        printf >&2 '%b[ERROR]%b exit code %d: ' "$RED" "$NC" "$code"
        printf >&2 '%q ' "$@"
        printf >&2 '\n'
    fi
    return "$code"
}

die() { printf >&2 '%binstall-macos: %s%b\n' "$RED" "$*" "$NC"; exit 2; }
pass() { passed=$((passed + 1)); printf 'PASS %s: %s\n' "$stage" "$1"; }
fail() { failed=$((failed + 1)); printf 'FAIL %s: %s: %s\n' "$stage" "$1" "$(printf '%s' "$2" | tr '\n' ' ' | cut -c1-400)"; }
skip() { printf 'SKIP %s: %s: %s\n' "$stage" "$1" "$2"; }

# check NAME REASON COMMAND...
check() {
    local name=$1 reason=$2
    shift 2
    if "$@"; then pass "$name"; else fail "$name" "$reason"; fi
}

# same NAME EXPECTED FOUND
same() { if [ "$2" = "$3" ]; then pass "$1"; else fail "$1" "expected '$2', found '$3'"; fi; }

# An empty text is good: it lists what is wrong.
nothing() { if [ -z "$2" ]; then pass "$1"; else fail "$1" "$2"; fi; }

finish() {
    printf '%d passed, %d failed\n' "$passed" "$failed"
    [ "$failed" -eq 0 ]
    exit
}

# wait_for SECONDS COMMAND...
wait_for() {
    local end=$((SECONDS + $1))
    shift
    until "$@"; do
        [ "$SECONDS" -lt "$end" ] || return 1
        sleep 1
    done
}

# macOS has no `timeout`; the alarm outlives the exec.
limited() { perl -e 'alarm shift; exec @ARGV or exit 127' "$@"; }

# ----------------------------------------------------------------------------------------------------------------------
# What the agent and launchd say

api() { curl -sS --noproxy '*' --max-time 10 "$API$1"; }
# Not `grep -q`: it ends at the first match, and with pipefail the signal that the writer then gets is a failure.
answers() { api /api/v1/info 2> /dev/null | grep -F '"version"' > /dev/null; }
charts() { api /api/v1/charts 2> /dev/null | tr -d ' \t\n'; }
has_context() { charts | grep -F "\"context\":\"$1\"" > /dev/null; }
has_function() { api /api/v1/functions | grep -F "\"$1\"" > /dev/null; }
has_chart() { charts | grep -F "\"id\":\"$1\"" > /dev/null; }
processes_of_root() {
    api '/api/v1/data?chart=user.root_processes&after=-10&points=1&format=csv' 2> /dev/null | tr -d '\r' |
        awk -F, 'NR == 2 { found = $2 } END { exit !(found > 20) }'
}

not_loaded() { ! loaded; }
loaded() { launchctl print "$SERVICE" > /dev/null 2>&1; }
job() { launchctl print "$SERVICE" 2> /dev/null | sed -n "s/^[[:space:]]*$1 = //p" | head -n 1; }
running() { [ -n "$(job pid)" ]; }
stopped() { ! running; }
new_process() { local now; now=$(job pid); [ -n "$now" ] && [ "$now" != "$1" ]; }

guid() { cat "$LIB/registry/netdata.public.unique.id" 2> /dev/null; }
inode() { /usr/bin/stat -f %i "$1" 2> /dev/null; }
agent_kind() {
    if LC_ALL=C grep -qF -e '-DENABLE_RUST_DAEMON=On' "$PREFIX/usr/sbin/netdata"; then echo Rust; else echo C; fi
}

# The crash reports of macOS about our programs since `reports_seen`.
reports() { find /Library/Logs/DiagnosticReports -name '*.ips' 2> /dev/null | grep -E '/(netdata|nd-|ndsudo|[a-z.-]+[.-]plugin)' | sort; }
reports_seen() { reports > "$STATE/reports"; }
new_reports() {
    reports | comm -13 "$STATE/reports" - | while IFS= read -r report; do
        printf '%s (%s); ' "$report" "$(grep -m 1 -oE 'Code Signature Invalid|"signal":"[A-Z]+"' "$report")"
    done
}

has_new_report() { [ -n "$(new_reports)" ]; }

# ----------------------------------------------------------------------------------------------------------------------
# What must be kept

# The average of each dimension of system.cpu from $1 to $2, in seconds since 1970. Without `unaligned` the agent moves the
# window to a multiple of its length, which can end in the future.
cpu() {
    api "/api/v1/data?chart=system.cpu&after=$1&before=$2&points=1&group=average&format=csv&options=seconds,unaligned" | sed -n 2p | tr -d '\r'
}

# The same to 1%: both agents round when they store and when they print.
same_history() {
    awk -v a="$1" -v b="$2" 'BEGIN {
        n = split(a, x, ","); m = split(b, y, ",")
        if (n < 2 || n != m) exit 1
        for (i = 2; i <= n; i++) {
            if (x[i] !~ /^-?[0-9.]+([eE][-+]?[0-9]+)?$/ || y[i] !~ /^-?[0-9.]+([eE][-+]?[0-9]+)?$/) exit 1
            d = x[i] - y[i]; if (d < 0) d = -d
            s = x[i] < 0 ? -x[i] : x[i]
            if (d > 0.01 * s + 0.001) exit 1
        }
    }'
}

# When our alert was raised first, by the log of alerts.
first_alert() {
    api /api/v1/alarm_log | perl -MJSON::PP -0777 -ne '
        my @when = sort { $a <=> $b } map { $_->{when} } grep { $_->{name} eq "kept_alert" } @{ decode_json($_) };
        print $when[0] if @when'
}

contains() { case "$2" in *"$1"*) ;; *) return 1 ;; esac; }
# The history is compared with itself: that only passes for a row of numbers.
remembered() {
    same_history "$(cat "$STATE/history")" "$(cat "$STATE/history")" && [ -s "$STATE/alert" ] && contains kept.example "$(cat "$STATE/registry")"
}

# What the registry knows about the person of $STATE/person. The first answer only gives a cookie, to see whether the
# browser sends it back; the second one makes the person.
registry() {
    local person=
    [ ! -s "$STATE/person" ] || person=$(cat "$STATE/person")
    curl -sS --noproxy '*' --max-time 10 -D "$STATE/headers" ${person:+-H "Cookie: netdata_registry_id=$person"} \
        "$API/api/v1/registry?action=access&machine=$(guid)&name=$1&url=http%3A%2F%2F$1.example%3A19999%2F"
    sed -n 's/^[Ss]et-[Cc]ookie: netdata_registry_id=\([0-9a-fA-F-]*\).*/\1/p' "$STATE/headers" | head -n 1 > "$STATE/cookie"
    [ ! -s "$STATE/cookie" ] || cp "$STATE/cookie" "$STATE/person"
}

write_configuration() {
    run mkdir -p "$STATE" "$CONFIG/health.d" || die "no place for the configuration"
    cat > "$CONFIG/netdata.conf" << 'EOF'
# kept by tests/install-macos.sh
[global]
    crash reports = off
[registry]
    enabled = yes
    registry to announce = http://127.0.0.1:19999
EOF
    cat > "$CONFIG/health.d/kept.conf" << 'EOF'
 template: kept_alert
       on: system.cpu
   lookup: average -10s unaligned of user
    units: %
    every: 10s
     crit: $this >= 0
     info: always raised, to see that the log of alerts is kept
       to: silent
EOF
    # Port 1 answers nobody: the file must be kept, nothing leaves the machine.
    printf '[global]\n  url = https://127.0.0.1:1\n  token = kept\n' > "$CONFIG/claim.conf"
}

configuration() { (cd "$CONFIG" && shasum netdata.conf health.d/kept.conf claim.conf; cd "$LIB" && find cloud.d -name '*.pem' -exec shasum {} +) 2>&1; }

remember() {
    local now
    wait_for 180 has_chart system.cpu || return 1
    # two minutes of values, and then some seconds for the last ones to be stored
    run sleep 130
    now=$(($(date +%s) - 10))
    echo "$((now - 120)) $now" > "$STATE/window"
    # shellcheck disable=SC2046
    cpu $(cat "$STATE/window") > "$STATE/history"
    guid > "$STATE/guid"
    configuration > "$STATE/configuration"
    first_alert > "$STATE/alert"
    registry kept > /dev/null
    registry kept > "$STATE/registry"
    printf >&2 'remembered: history %s, alert %s\n' "$(cat "$STATE/history")" "$(cat "$STATE/alert")"
}

check_remembered() {
    check "there is history, an alert and a registry to keep" \
        "history '$(cat "$STATE/history")', alert '$(cat "$STATE/alert")', registry '$(cat "$STATE/registry")'" \
        remembered
}

check_kept() {
    local found
    check "the API answers" "nothing at $API" wait_for 180 answers
    same "the GUID of the machine is kept" "$(cat "$STATE/guid")" "$(guid)"
    same "configuration, claim.conf and keys are kept" "$(cat "$STATE/configuration")" "$(configuration)"
    wait_for 120 has_chart system.cpu
    # shellcheck disable=SC2046
    found=$(cpu $(cat "$STATE/window"))
    check "history is kept" "was '$(cat "$STATE/history")', is '$found'" same_history "$(cat "$STATE/history")" "$found"
    same "the log of alerts is kept" "$(cat "$STATE/alert")" "$(first_alert)"
    found=$(registry "after$SECONDS")
    check "the registry knows the person and the old address" "$found" contains kept.example "$found"
}

# ----------------------------------------------------------------------------------------------------------------------
# Checks of an installation

check_files() {
    local file wrong list expected
    wrong=
    list=$(find "$PREFIX/usr" -type f -perm +111 -print | while IFS= read -r file; do
        case "$(file -b "$file")" in (Mach-O*) printf '%s\n' "$file" ;; esac
    done)
    check "there are programs" "none below $PREFIX/usr" [ -n "$list" ]

    while IFS= read -r file; do
        codesign --verify --strict "$file" 2> /dev/null || wrong="$wrong$file; "
    done <<< "$list"
    nothing "all signatures are valid" "$wrong"

    # A program that lacks a library, or needs a newer macOS, ends before its first line.
    wrong=
    while IFS= read -r file; do
        local option=--version code=0 output
        [ "${file##*/}" != netdata ] || option=-V
        output=$(limited 20 "$file" "$option" < /dev/null 2>&1) || code=$?
        if [ "$code" -eq 134 ] || [ "$code" -eq 137 ] ||
            printf '%s' "$output" | grep -E 'dyld\[|Library not loaded|Symbol not found' > /dev/null; then
            wrong="$wrong$file: exit code $code $(printf '%s' "$output" | head -n 2 | tr '\n' ' '); "
        fi
    done <<< "$list"
    nothing "all programs load" "$wrong"

    wrong=
    for file in "$PLUGINS"/*; do
        [ -f "$file" ] || continue
        case " $SETUID_PROGRAMS " in
            *" ${file##*/} "*) expected='root:netdata 4750' ;;
            *) case "$file" in
                */cgroup-network-helper.sh) expected='root:netdata 0750' ;;
                *.sh) expected='root:daemon 0755' ;;
                *plugin) expected='root:netdata 0750' ;;
                *) continue ;;
            esac ;;
        esac
        [ "$(/usr/bin/stat -f '%Su:%Sg %Mp%Lp' "$file")" = "$expected" ] ||
            wrong="$wrong${file##*/} is $(/usr/bin/stat -f '%Su:%Sg %Mp%Lp' "$file"), not $expected; "
    done
    for file in $SETUID_PROGRAMS; do [ -f "$PLUGINS/$file" ] || wrong="$wrong$file is missing; "; done
    nothing "owners and rights of the plugins" "$wrong"
    # shellcheck disable=SC2086 # one name on each line
    nothing "no other program is setuid" "$(find "$PREFIX" -type f -perm -4000 | sed 's|.*/||' | sort | grep -vxF "$(printf '%s\n' $SETUID_PROGRAMS)")"

    wrong=
    for file in "$LIB" "$PREFIX/var/cache/netdata" "$PREFIX/var/log/netdata"; do
        [ "$(/usr/bin/stat -f %Su "$file")" = netdata ] || wrong="$wrong$file belongs to $(/usr/bin/stat -f %Su "$file"); "
    done
    nothing "the directories of the data belong to netdata" "$wrong"
    nothing "nobody but root can change a program" "$(find "$PREFIX/usr/sbin" "$PREFIX/usr/libexec" \( ! -user root -o -perm +022 \) ! -type l)"
    nothing "no left-over files of the installer" "$(find "$PREFIX/usr/libexec" "$CONFIG" -name '*-e' -o -name '*.old')"
}

check_service() {
    local others
    check "launchd runs the agent" "$(launchctl print "$SERVICE" 2>&1 | head -n 20)" wait_for 60 running
    same "launchd waits 150 s for a stop" 150 "$(job 'exit timeout')"
    same "launchd does not throttle the agent" 'interactive (4)' "$(job 'spawn type')"
    check "the API answers" "nothing at $API" wait_for 180 answers
    same "the agent runs as netdata" netdata "$(ps -o user= -p "$(job pid)" | tr -d ' ')"
    run sleep 20 # the plugins start
    others=$(ps -axo user=,comm= | grep -F "$PREFIX/" | grep -v '^netdata ' |
        grep -vE "/($(printf '%s' "$SETUID_PROGRAMS" | tr ' ' '|' | sed 's/\./\\./g'))\$")
    nothing "only the setuid programs run as another user" "$others"
    same "the run directory belongs to netdata" netdata "$(/usr/bin/stat -f %Su /var/run/netdata 2>&1)"
    check "netdatacli reaches the agent" "ping fails" limited 30 "$PREFIX/usr/sbin/netdatacli" ping > /dev/null
}

check_metrics() {
    local context function functions
    for context in system.cpu system.ram system.load disk.io net.net app.cpu_utilization; do
        check "charts of $context" "not there after 120 s" wait_for 120 has_context "$context"
    done
    # An apps.plugin without the rights of root reads nothing of the processes of others.
    check "apps.plugin reads the processes of root" "user.root_processes is not above 20" wait_for 60 processes_of_root
    functions=$(api /api/v1/functions)
    for function in processes network-connections macos-logs; do
        check "the Function $function is offered" "$(printf '%s' "$functions" | head -c 300)" \
            wait_for 60 has_function "$function"
    done
    nothing "the limit of open files was raised" "$(grep -h -i setrlimit "$PREFIX"/var/log/netdata/*.log | tail -n 2)"
}

check_crash() {
    local pid
    pid=$(job pid)
    [ -n "$pid" ] || { fail "a crashed agent starts again" "it does not run"; return; }
    run kill -ABRT "$pid"
    check "a crashed agent starts again" "no new process after 90 s" wait_for 90 new_process "$pid"
    check "the API answers after the crash" "nothing at $API" wait_for 180 answers
    # The metrics of the last minutes were in memory only, with the C agent too: of what was before, only the identity is
    # checked, and new values are noted for the steps behind this one.
    same "the GUID outlives the crash" "$(cat "$STATE/guid")" "$(guid)"
    # macOS writes the report of this crash some time later, and it must not count as a new one
    wait_for 90 has_new_report || printf >&2 'no report of the crash after 90 s\n'
    reports_seen
    remember
    check_remembered
}

check_stop_and_start() {
    local begin pid
    run limited 60 "$PREFIX/usr/sbin/netdatacli" shutdown-agent
    check "netdatacli shutdown-agent stops it" "runs after 150 s" wait_for 150 stopped
    run sleep 25 # launchd would start it again after 10
    check "a stopped agent stays stopped" "launchd started it again, last exit code $(job 'last exit code')" stopped
    same "the exit code of a stop" 0 "$(job 'last exit code')"

    run launchctl kickstart "$SERVICE"
    check "launchctl kickstart starts it" "nothing at $API" wait_for 180 answers
    pid=$(job pid)
    begin=$SECONDS
    run launchctl kill SIGTERM "$SERVICE"
    check "launchctl kill SIGTERM stops it" "runs after 150 s" wait_for 150 stopped
    printf >&2 'The stop of process %s took %d s.\n' "$pid" $((SECONDS - begin))
    same "its exit code" 0 "$(job 'last exit code')"
}

# The installer with the option --dont-start-it on a stopped agent, and the start command for a service that is not loaded.
check_install_without_start() {
    "$1" --dont-start-it
    check "--dont-start-it installs" "exit code $?" [ $? -eq 0 ]
    run sleep 15
    check "--dont-start-it does not start a stopped agent" "it runs" stopped
    run launchctl bootstrap system "$PLIST"
    check "the service can be loaded afterwards" "nothing at $API" wait_for 180 answers
}

check_trust() {
    local output
    if [ "${CLOUD_TLS:-0}" != 1 ]; then
        skip "the certificate of Netdata Cloud is trusted" "set CLOUD_TLS=1"
        return
    fi
    run cp -p "$CONFIG/claim.conf" "$STATE/claim.conf"
    printf '[global]\n  url = https://app.netdata.cloud\n  token = 00000000-not-a-token\n' > "$CONFIG/claim.conf"
    output=$(limited 90 "$PREFIX/usr/sbin/netdatacli" reload-claiming-state 2>&1)
    output="$output $(grep -h -i claim "$PREFIX"/var/log/netdata/*.log | tail -n 5)"
    run cp -p "$STATE/claim.conf" "$CONFIG/claim.conf"
    printf >&2 'answer to the claim: %s\n' "$output"
    if printf '%s' "$output" | grep -iE 'certificate|tls|ssl|resolve|connect' > /dev/null; then
        fail "the certificate of Netdata Cloud is trusted" "$output"
    else
        pass "the certificate of Netdata Cloud is trusted"
    fi
}

check_removed() {
    run bash "$PREFIX/usr/libexec/netdata/netdata-uninstaller.sh" --yes --force --env "$CONFIG/.environment"
    check "the uninstaller ends well" "exit code $?" [ $? -eq 0 ]
    check "launchd has no service" "$SERVICE is loaded" not_loaded
    nothing "no process is left" "$(ps -axo pid=,comm= | grep -F "$PREFIX/")"
    nothing "no files are left" "$(ls -d "$PREFIX" "$PLIST" 2> /dev/null)"
    nothing "the account is gone" "$(dscl . -list /Users | grep -x netdata)"
    nothing "the group is gone" "$(dscl . -list /Groups | grep -x netdata)"
    check "the home of the account is not removed: it belongs to the system" "/var/empty is gone" [ -d /var/empty ]
}

# ----------------------------------------------------------------------------------------------------------------------
# The ways to install

# The installer of the source tree, whose build is replaced by programs that do nothing but unpack the tree.
# shellcheck disable=SC2120 # check_install_without_start gives an option
install_tree() {
    local tools=$STATE/tools
    mkdir -p "$tools" "$STATE/tmp" || return 1
    # shellcheck disable=SC2016 # for the programs, not for this shell
    {
    printf '#!/bin/sh\n[ "$1" != --version ] || echo "cmake version 0 (none, a built tree is installed)"\n' > "$tools/cmake"
    printf '#!/bin/sh\ncase "$*" in --version) echo 0 ;; *install) exec tar --no-same-owner -xpf "$NETDATA_TEST_TREE" -C / ;; esac\n' > "$tools/ninja"
    printf '#!/bin/sh\nexit 1\n' > "$tools/pkg-config"
    # The updater installs the Rust agent only where it can build it.
    printf '#!/bin/sh\necho "${0##*/} 1.99.0 (none, a built tree is installed)"\n' | tee "$tools/cargo" > "$tools/rustc"
    }
    chmod 0755 "$tools"/*
    (cd "$SOURCE" && run env PATH="$tools:$PATH" TMPDIR="$STATE/tmp" NETDATA_BUILD_DIR="$STATE/no-build/" \
        NETDATA_TEST_TREE="$tree" ./netdata-installer.sh --disable-telemetry --install-no-prefix "$PREFIX" --dont-wait "$@")
}

# build_and_install C|Rust
build_and_install() {
    local kind=$1 options=
    shift
    [ "$kind" = C ] || options='-DENABLE_RUST_DAEMON=On -DENABLE_RUST_PLUGINS=On'
    (cd "$SOURCE" && run env MAKEOPTS="-j${JOBS:-2}" CARGO_BUILD_JOBS="${JOBS:-2}" NETDATA_RUST_LTO=Off NETDATA_BUILD_DIR="$STATE/build-$kind/" \
        NETDATA_CMAKE_OPTIONS="-DCMAKE_OSX_DEPLOYMENT_TARGET=$(sw_vers -productVersion | cut -d . -f 1).0 $options" \
        ./netdata-installer.sh --dev --dont-wait --disable-telemetry --install-no-prefix "$PREFIX" "$@")
}

# A release as the updater finds it on the servers, made of this source tree.
make_release() {
    local version name=
    version=$(cat "$SOURCE/packaging/version")
    name=netdata-${version%%-*}
    run rm -rf "$STATE/release" && run mkdir -p "$STATE/release" || return 1
    run tar -C "$SOURCE" --no-xattrs --no-mac-metadata --exclude ./.git --exclude ./build -s "|^\.|$name|" -czf "$STATE/release/$name.tar.gz" . || return 1
    printf '%s\n' "$version" > "$STATE/release/Version"
    printf '%s.tar.gz %s %s\n' "$name" "$(wc -c < "$STATE/release/$name.tar.gz" | tr -d ' ')" \
        "$(shasum -a 256 "$STATE/release/$name.tar.gz" | cut -d ' ' -f 1)" > "$STATE/release/Manifest"
}

update() {
    run env MAKEOPTS="-j${JOBS:-2}" CARGO_BUILD_JOBS="${JOBS:-2}" NETDATA_RUST_LTO=Off \
        "$PREFIX/usr/libexec/netdata/netdata-updater.sh" --not-running-from-cron --non-interactive --offline-install-source "$STATE/release"
}

# The updater, with the same programs in place of a build.
update_tree() {
    make_release || return 1
    run env PATH="$STATE/tools:$PATH" NETDATA_TEST_TREE="$tree" NETDATA_BUILD_DIR="$STATE/no-build/" \
        "$PREFIX/usr/libexec/netdata/netdata-updater.sh" --not-running-from-cron --non-interactive --offline-install-source "$STATE/release"
}

# ----------------------------------------------------------------------------------------------------------------------
# Phases

phase_run() {
    local before pid
    stage='clean machine'
    nothing "no Homebrew, no developer tools, no Netdata" "$(ls -d /opt/homebrew /usr/local/Homebrew "$PREFIX" "$PLIST" 2> /dev/null; xcode-select -p 2> /dev/null; dscl . -list /Users | grep -x netdata)"
    write_configuration
    reports_seen

    stage=install
    install_tree
    check "the installer ends well" "exit code $?" [ $? -eq 0 ]
    check_files
    check_service
    check_metrics
    if [ "$(agent_kind)" = Rust ] && [ -f "$SOURCE/tests/ndsudo-macos.sh" ]; then
        run bash "$SOURCE/tests/ndsudo-macos.sh" --rust "$PLUGINS/ndsudo"
        check "tests/ndsudo-macos.sh" "exit code $?" [ $? -eq 0 ]
    fi
    check_trust
    nothing "no crash reports" "$(new_reports)"
    remember
    check_remembered

    stage=crash
    check_crash

    stage='stop and start'
    check_stop_and_start
    check_install_without_start install_tree
    check_kept

    stage='update while it runs'
    before=$(inode "$PREFIX/usr/sbin/netdata")
    pid=$(job pid)
    install_tree
    check "the installer ends well" "exit code $?" [ $? -eq 0 ]
    check "the program is a new file, not an overwritten one" "the same inode" [ "$before" != "$(inode "$PREFIX/usr/sbin/netdata")" ]
    check "the new program runs" "process $pid is still there" new_process "$pid"
    check_kept
    check_files
    nothing "no program was killed for its signature" "$(new_reports)"
    before_reboot
}

before_reboot() {
    remember
    job pid > "$STATE/pid"
    sysctl -n kern.boottime > "$STATE/boot"
    printf >&2 'Now restart the machine and run the phase after-reboot.\n'
}

phase_after_reboot() {
    stage=reboot
    [ -f "$STATE/boot" ] || die "run the phase run or build before"
    check "the machine was restarted" "the same start time" [ "$(cat "$STATE/boot")" != "$(sysctl -n kern.boottime)" ]
    check_service
    check_kept
    nothing "no crash reports" "$(new_reports)"
}

# change_to C|Rust STAGE COMMAND...: installs over the running agent, and sees that all is kept and runs.
change_to() {
    local kind=$1
    stage=$2
    shift 2
    "$@"
    check "the installer ends well" "exit code $?" [ $? -eq 0 ]
    same "the agent" "$kind" "$(agent_kind)"
    check_files
    check_service
    check_kept
    remember
    check_remembered
}

phase_switch() {
    local before c=$1 rust=$2
    stage='C installed'
    nothing "no Netdata before" "$(ls -d "$PREFIX" "$PLIST" 2> /dev/null)"
    write_configuration
    reports_seen
    tree=$c
    install_tree
    check "the installer ends well" "exit code $?" [ $? -eq 0 ]
    same "the agent" C "$(agent_kind)"
    check_files
    check_service
    remember
    check_remembered

    tree=$rust
    change_to Rust 'C to Rust' install_tree
    check_metrics
    before=$(inode "$PREFIX/usr/sbin/netdata")
    change_to Rust 'update of Rust' update_tree
    check "the program is new" "the same inode" [ "$before" != "$(inode "$PREFIX/usr/sbin/netdata")" ]
    tree=$c
    change_to C 'Rust to C' install_tree
    nothing "no crash reports" "$(new_reports)"
    before_reboot
}

phase_remove() {
    stage=remove
    check_removed
}

phase_build() {
    local tool before
    for tool in cmake pkg-config cargo go curl; do command -v "$tool" > /dev/null || die "$tool is missing"; done
    stage='C installed'
    nothing "no Netdata before" "$(ls -d "$PREFIX" "$PLIST" 2> /dev/null)"
    write_configuration
    reports_seen
    build_and_install C
    check "the installer ends well" "exit code $?" [ $? -eq 0 ]
    same "the agent" C "$(agent_kind)"
    check_files
    check_service
    remember
    check_remembered

    stage='C to Rust'
    build_and_install Rust
    check "the installer ends well" "exit code $?" [ $? -eq 0 ]
    same "the agent" Rust "$(agent_kind)"
    check_files
    check_service
    check_kept
    check_metrics
    remember
    check_remembered

    stage='update of Rust'
    before=$(inode "$PREFIX/usr/sbin/netdata")
    make_release && update
    check "the updater ends well" "exit code $?" [ $? -eq 0 ]
    check "the program is new" "the same inode" [ "$before" != "$(inode "$PREFIX/usr/sbin/netdata")" ]
    same "the agent" Rust "$(agent_kind)"
    check_files
    check_service
    check_kept
    remember
    check_remembered

    stage='Rust to C'
    build_and_install C
    check "the installer ends well" "exit code $?" [ $? -eq 0 ]
    same "the agent" C "$(agent_kind)"
    check_files
    check_service
    check_kept
    nothing "no crash reports" "$(new_reports)"
    before_reboot
}

# ----------------------------------------------------------------------------------------------------------------------

[ "${1:-}" = --disposable-machine ] || die "this changes and deletes accounts, services and data: it runs only with --disposable-machine, in a virtual machine that is thrown away"
[ "$(uname -s)" = Darwin ] || die "this is for macOS"
[ "$(sysctl -n kern.hv_vmm_present 2> /dev/null)" = 1 ] || die "this is not a virtual machine"
[ "$(id -u)" -eq 0 ] || die "run it with sudo"
[ -x "$SOURCE/netdata-installer.sh" ] || die "no source tree around this script"
umask 022

# The full path of an archive, if it is one of a built tree.
archive() {
    { [ -n "$1" ] && [ -f "$1" ]; } || die "needs the archive of a built tree"
    [ "$(tar -tf "$1" 2> /dev/null | head -n 1)" = usr/local/netdata/ ] || die "$1 must hold usr/local/netdata and nothing above it"
    printf '%s/%s\n' "$(cd "$(dirname "$1")" && pwd -P)" "$(basename "$1")"
}

tree=
case "${2:-}" in
    run)
        tree=$(archive "${3:-}") || exit 2
        phase_run
        ;;
    switch)
        c=$(archive "${3:-}") && rust=$(archive "${4:-}") || exit 2
        phase_switch "$c" "$rust"
        ;;
    after-reboot) phase_after_reboot ;;
    remove) phase_remove ;;
    build) phase_build ;;
    *) die "phases: run TREE.tar, switch C.tar RUST.tar, after-reboot, remove, build" ;;
esac
finish
