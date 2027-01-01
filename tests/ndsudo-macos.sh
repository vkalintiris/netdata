#!/usr/bin/env bash
#
# macOS checks for ndsudo, with sudo and a user `netdata`.
#
# usage: tests/ndsudo-macos.sh [--rust] /path/to/ndsudo
#
# All cases hold for the C program and, with --rust, for the one in Rust (src/crates/plugins/ndsudo). One thing differs:
# the one in Rust runs only programs that nobody but root can change, so it refuses a smartctl of Homebrew, with exit
# code 4, where the C program runs it. With --rust that refusal is checked if there is such a smartctl, and a stand-in
# that belongs to root is put into /usr/local/sbin for the time of the run, unless a smartctl of root is installed.

set -euo pipefail

RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
GRAY='\033[0;90m'
NC='\033[0m'

rust=0
if [[ "${1:-}" == --rust ]]; then
    rust=1
    shift
fi
ndsudo="${1:?usage: $0 [--rust] /path/to/ndsudo}"
ndsudo_cmd=(sudo "${ndsudo}")
ndsudo_as_netdata_cmd=(sudo -u netdata "${ndsudo}")

print_command() {
    printf '%b%s >%b %b' "${GRAY}" "$(pwd)" "${NC}" "${YELLOW}" >&2
    printf '%q ' "$@" >&2
    printf '%b\n' "${NC}" >&2
}

fail_command() {
    local message="$1"
    shift

    printf '%b%s%b\n' "${RED}" '-------------------------------------------------------------------------------' "${NC}" >&2
    printf '%b[ERROR]%b %s\n' "${RED}" "${NC}" "${message}" >&2
    printf '%b        Command:%b ' "${RED}" "${NC}" >&2
    printf '%q ' "$@" >&2
    printf '\n%b        Working dir:%b %s\n' "${RED}" "${NC}" "$(pwd)" >&2
    printf '%b%s%b\n' "${RED}" '-------------------------------------------------------------------------------' "${NC}" >&2
    return 1
}

run_expect() {
    local expected="$1"
    local rc
    shift

    print_command "$@"
    set +e
    "$@"
    rc=$?
    set -e

    if [[ "${rc}" -ne "${expected}" ]]; then
        fail_command "expected exit code ${expected}, got ${rc}" "$@"
        return 1
    fi

    printf '%b[OK]%b exit code %d\n' "${GREEN}" "${NC}" "${rc}" >&2
}

run_expect_output() {
    local expected="$1"
    local required="$2"
    local forbidden="$3"
    local output rc
    shift 3

    print_command "$@"
    set +e
    output=$("$@" 2>&1)
    rc=$?
    set -e

    if [[ "${rc}" -ne "${expected}" ]]; then
        printf '%s\n' "${output}" >&2
        fail_command "expected exit code ${expected}, got ${rc}" "$@"
        return 1
    fi
    if [[ "${output}" != *"${required}"* ]]; then
        printf '%s\n' "${output}" >&2
        fail_command "output does not contain the selected first value" "$@"
        return 1
    fi
    if [[ "${output}" == *"${forbidden}"* ]]; then
        printf '%s\n' "${output}" >&2
        fail_command "output contains an ignored duplicate value" "$@"
        return 1
    fi

    printf '%s\n' "${output}" >&2
    printf '%b[OK]%b first duplicate value selected\n' "${GREEN}" "${NC}" >&2
}

run_expect_smartctl_json() {
    local expected_device="$1"
    local output rc
    shift

    print_command "$@"
    set +e
    output=$("$@" 2>&1)
    rc=$?
    set -e

    # the Perl of macOS: jq is there only since macOS 15
    # shellcheck disable=SC2016 # variables of Perl
    if ! printf '%s' "${output}" | /usr/bin/perl -MJSON::PP -0777 -e '
        my $smartctl = decode_json(<STDIN>)->{smartctl};
        my @expected = ("smartctl", "--json", "--all", "--log", "ssd", $ARGV[0], "--device", "nvme", "--nocheck", "standby");
        exit 1 unless $smartctl->{exit_status} =~ /^[0-9]+$/;
        exit 1 unless join("\n", @{$smartctl->{argv}}) eq join("\n", @expected);
        ' "${expected_device}" 2>/dev/null; then
        printf '%s\n' "${output}" >&2
        fail_command "normal invocation did not execute smartctl with the expected argv (exit code ${rc})" "$@"
        return 1
    fi

    printf '%b[OK]%b normal invocation returned smartctl JSON with the expected argv (exit code %d)\n' \
        "${GREEN}" "${NC}" "${rc}" >&2
}

print_command sudo test -x "${ndsudo}"
if ! sudo test -x "${ndsudo}"; then
    fail_command "ndsudo is not executable" sudo test -x "${ndsudo}"
fi

# What this run created, to be removed at its end.
stand_in=
stand_in_dir=
varnish_fixtures=
cleanup() {
    [[ -z "${stand_in}" ]] || sudo rm -f -- "${stand_in}"
    [[ -z "${stand_in_dir}" ]] || sudo rmdir -- "${stand_in_dir}"
    [[ -z "${varnish_fixtures}" ]] || sudo rm -rf -- "${varnish_fixtures}"
}
trap cleanup EXIT

# Prints its arguments as smartctl does in its JSON. They need no quoting: ndsudo lets no such character pass.
install_stand_in() {
    local path=/usr/local/sbin/smartctl
    if sudo test -e "${path}" || sudo test -L "${path}"; then
        fail_command "'${path}' exists and ndsudo does not run it; not overwriting it" ls -le "${path}"
    fi
    if [[ ! -d /usr/local/sbin ]]; then
        sudo mkdir -m 0755 /usr/local/sbin
        stand_in_dir=/usr/local/sbin
    fi
    stand_in="${path}"
    # shellcheck disable=SC2016 # expanded when the stand-in runs
    printf '%s\n' '#!/bin/sh' \
        'printf "{\"smartctl\":{\"exit_status\":0,\"argv\":[\"smartctl\""' \
        'for a in "$@"; do printf ",\"%s\"" "$a"; done' \
        'echo "]}}"' | sudo tee "${path}" >/dev/null
    sudo chown root:wheel "${path}"
    sudo chmod 0755 "${path}"
}

if [[ "${rust}" -eq 1 ]]; then
    scan_cmd=("${ndsudo_cmd[@]}" --test smartctl-json-scan)
    print_command "${scan_cmd[@]}"
    scan_output=$("${scan_cmd[@]}" 2>&1) && scan_rc=0 || scan_rc=$?
    printf '%s\n' "${scan_output}" >&2
    if [[ "${scan_rc}" -ne 0 ]]; then
        if [[ "${scan_rc}" -ne 4 || "${scan_output}" != "smartctl : not available in PATH."* ]]; then
            fail_command "expected exit code 0 or 4 from the search, got ${scan_rc}" "${scan_cmd[@]}"
        fi
        if [[ -x /opt/homebrew/bin/smartctl && "${scan_output}" != *"is not run as root"* ]]; then
            fail_command "the refusal of Homebrew's smartctl has no reason" "${scan_cmd[@]}"
        fi
        install_stand_in
    fi
else
    print_command command -v smartctl
    if ! command -v smartctl >/dev/null; then
        fail_command "smartctl is not available" command -v smartctl
    fi
fi

iokit_path='IOService:/ExampleController(Example)@0/Namespace@1'

# The nonexistent synthetic path exercises normal execution without touching a device.
run_expect_smartctl_json "${iokit_path}" "${ndsudo_as_netdata_cmd[@]}" smartctl-json-device-info \
    --deviceName "${iokit_path}" --deviceType nvme --powerMode standby
run_expect 0 "${ndsudo_cmd[@]}" --test smartctl-json-device-info \
    --deviceName "${iokit_path}" --deviceType nvme --powerMode standby
run_expect 0 "${ndsudo_cmd[@]}" --test smartctl-json-sat-probe \
    --deviceName "${iokit_path}" --powerMode standby
run_expect 0 "${ndsudo_cmd[@]}" --test smartctl-json-device-info \
    --deviceName /dev/disk0 --deviceType nvme --powerMode standby

printf -v suffix '%*s' 498 ''
max_path="IOService:/${suffix// /A}@1"
run_expect 0 "${ndsudo_cmd[@]}" --test smartctl-json-device-info \
    --deviceName "${max_path}" --deviceType nvme --powerMode standby

printf -v suffix '%*s' 499 ''
overlong_path="IOService:/${suffix// /A}@1"
run_expect 2 "${ndsudo_cmd[@]}" --test smartctl-json-device-info \
    --deviceName "${overlong_path}" --deviceType nvme --powerMode standby

run_expect 5 "${ndsudo_cmd[@]}" --test smartctl-json-device-info \
    --deviceType nvme --powerMode standby
# Values starting with '-' are rejected, so that smartctl cannot parse them as options.
run_expect 5 "${ndsudo_cmd[@]}" --test smartctl-json-device-info \
    --deviceName --version --deviceType nvme --powerMode standby
run_expect 5 "${ndsudo_cmd[@]}" --test smartctl-json-device-info \
    --deviceName /dev/disk0 --deviceType -x --powerMode standby
run_expect_output 0 "${iokit_path}" /dev/disk0 "${ndsudo_cmd[@]}" --test smartctl-json-device-info \
    --deviceName "${iokit_path}" --deviceName /dev/disk0 --deviceType nvme --powerMode standby
run_expect 2 "${ndsudo_cmd[@]}" --test smartctl-json-device-info \
    --deviceName /dev/disk0 --deviceName "${iokit_path}" --deviceType nvme --powerMode standby

run_expect 2 "${ndsudo_cmd[@]}" --test fail2ban-client-status-jail --jail 'name@example'
run_expect 2 "${ndsudo_cmd[@]}" --test smartctl-json-device-info \
    --deviceName 'disk(Example)@0' --deviceType nvme --powerMode standby
run_expect 2 "${ndsudo_cmd[@]}" --test smartctl-json-device-info \
    --deviceName /dev/disk0 --deviceType 'nvme@example' --powerMode standby
run_expect 2 "${ndsudo_cmd[@]}" --test smartctl-json-device-info \
    --deviceName 'IOService:/Example;Controller@0' --deviceType nvme --powerMode standby

# varnishstat-stats checks --instanceName before the executable search, so an accepted value fails later
# with 4 (varnishstat is not installed) and a rejected one with 2. The caller is the netdata user.
varnish_fixtures=$(sudo mktemp -d /Library/ndsudo-test.XXXXXX)
sudo chmod 0755 "${varnish_fixtures}"
sudo mkdir -m 0755 "${varnish_fixtures}/trusted" "${varnish_fixtures}/acl"
sudo chmod +a "everyone deny delete" "${varnish_fixtures}/acl"
# every component of the fixture paths must pass the checks too
ls -led / /Library "${varnish_fixtures}" "${varnish_fixtures}/trusted" "${varnish_fixtures}/acl" >&2
run_expect 4 "${ndsudo_as_netdata_cmd[@]}" --test varnishstat-stats --instanceName "${varnish_fixtures}/trusted"
run_expect 4 "${ndsudo_as_netdata_cmd[@]}" --test varnishstat-stats --instanceName node1
run_expect 2 "${ndsudo_as_netdata_cmd[@]}" --test varnishstat-stats --instanceName ../x
acl_cmd=("${ndsudo_as_netdata_cmd[@]}" --test varnishstat-stats --instanceName "${varnish_fixtures}/acl")
print_command "${acl_cmd[@]}"
acl_output=$("${acl_cmd[@]}" 2>&1) && acl_rc=0 || acl_rc=$?
if [[ "${acl_rc}" -ne 2 || "${acl_output}" != *"has an access control list"* ]]; then
    fail_command "expected exit code 2 for an access control list, got ${acl_rc}: ${acl_output}" "${acl_cmd[@]}"
fi

run_expect 1 "${ndsudo_cmd[@]}" --test
