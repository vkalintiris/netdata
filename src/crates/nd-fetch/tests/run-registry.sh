#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs the tests against a real registry, zot, and a proxy in front of it that injects faults. Everything listens on
# the loopback interface only and is removed afterwards. Needs docker, skopeo and python3.
#
# usage: run-registry.sh [TEST...]

set -euo pipefail

image=ghcr.io/project-zot/zot-minimal-linux-amd64@sha256:d471b023e81a1654d0c8bc85034d6424a50186af06aeb4f3ea75b69cb75d6568
cd "$(dirname "$0")/.."

test_binary=$(cargo test --offline -p nd-fetch --test registry --no-run --message-format=json 2>/dev/null |
  sed -n 's/.*"name":"registry".*"executable":"\([^"]*\)".*/\1/p')
[ -x "${test_binary}" ] || { echo "cannot build the test binary" >&2; exit 1; }

dir=$(mktemp -d)
name="nd-fetch-test-$$"
fault_pid=
cleanup() {
  [ -z "${fault_pid}" ] || kill "${fault_pid}" 2>/dev/null || true
  docker rm -f "${name}-open" "${name}-guarded" >/dev/null 2>&1 || true
  rm -rf "${dir}"
}
trap cleanup EXIT
trap 'exit 1' INT TERM

"${test_binary}" make "${dir}"

# The password is in tests/common/mod.rs.
echo 'user:$2b$05$abcdefghijklmnopqrstuuaqK2GzvvdzpyGxNlESsA0MPDBr3z0XK' >"${dir}/htpasswd"

# usage: zot NAME AUTH, prints the port
zot() {
  mkdir "${dir}/$1"
  cat >"${dir}/$1.json" <<JSON
{"distSpecVersion": "1.1.1", "storage": {"rootDirectory": "/store", "gc": false}, "log": {"level": "error"},
 "http": {"address": "0.0.0.0", "port": "5000", "tls": {"cert": "/tls/server.pem", "key": "/tls/server.key"}$2}}
JSON
  docker run -d --name "${name}-$1" --memory=512m --pids-limit=128 --user "$(id -u):$(id -g)" \
    -p 127.0.0.1::5000 -v "${dir}/$1:/store" -v "${dir}/tls:/tls:ro" -v "${dir}/htpasswd:/htpasswd:ro" \
    -v "${dir}/$1.json:/etc/zot/config.json:ro" "${image}" >/dev/null
  docker port "${name}-$1" 5000 | sed 's/.*://'
}

open=$(zot open '')
guarded=$(zot guarded ', "auth": {"htpasswd": {"path": "/htpasswd"}}')

for port in "${open}" "${guarded}"; do
  for _ in $(seq 50); do
    skopeo copy -q --all --dest-cert-dir "${dir}/trust" --dest-creds user:s3cr3t-passw0rd \
      "oci:${dir}/layout" "docker://localhost:${port}/netdata/agent:stable" 2>"${dir}/skopeo.log" && break
    sleep 0.2
  done || { cat "${dir}/skopeo.log" >&2; exit 1; }
done

fault=$((20000 + $$ % 10000))
python3 -I tests/fault.py "${fault}" "localhost:${open}" "${dir}/tls/server.pem" "${dir}/tls/server.key" \
  "${dir}/trust/ca.crt" 2>"${dir}/fault.log" &
fault_pid=$!

ND_FETCH_TEST="${dir} ${open} ${guarded} ${fault}" "${test_binary}" "$@"
