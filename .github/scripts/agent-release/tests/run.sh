#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs the scripts of agent-release.yml one after the other, from the plan to the channel, with small made-up trees, a key of
# its own, and two places to publish: a registry (zot) and object storage (rclone). Then it does what must be refused. All of it listens
# on the loopback interface only and is removed afterwards.
#
# usage: run.sh TOOL
#   TOOL  the program that make-tool.sh made
#
# Needs docker, oras, rclone, gpg, jq, openssl, git and Python with yaml and ruamel.yaml.

set -euo pipefail

image=ghcr.io/project-zot/zot-minimal-linux-amd64@sha256:d471b023e81a1654d0c8bc85034d6424a50186af06aeb4f3ea75b69cb75d6568
tool=$(realpath "${1:?usage: run.sh TOOL}")
tests=$(realpath "$(dirname "$0")")
real=$(realpath "${tests}/../../../..")
dir=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/agent-release-test.XXXXXX")
container="agent-release-test-$$"
files_pid='' storage_pid=''
cleanup() {
  [ -z "${files_pid}" ] || kill "${files_pid}" 2> /dev/null || true
  [ -z "${storage_pid}" ] || kill "${storage_pid}" 2> /dev/null || true
  docker rm -f "${container}" > /dev/null 2>&1 || true
  gpgconf --homedir "${dir}/gnupg" --kill all 2> /dev/null || true
  rm -rf "${dir}"
}
trap cleanup EXIT
trap 'exit 1' INT TERM
mkdir "${dir}/tmp"
# The scripts write their outputs to the standard output, wherever this runs.
unset GITHUB_OUTPUT GITHUB_PATH GITHUB_ACTIONS
export RUNNER_TEMP=${dir}/tmp

failed=0
report() { # NAME STATUS [LOG]
  if [ "$2" -eq 0 ]; then
    echo "ok   $1"
  else
    echo "FAIL $1"
    [ -z "${3:-}" ] || sed 's/^/     /' "$3" | tail -15
    failed=$((failed + 1))
  fi
}
works() { # NAME COMMAND...
  local name=$1 status=0
  shift
  "$@" > "${dir}/log" 2>&1 || status=$?
  report "${name}" "${status}" "${dir}/log"
}
# With the right message, because a command can fail for many reasons.
refused() { # NAME MESSAGE COMMAND...
  local name=$1 message=$2 status=0
  shift 2
  if "$@" > "${dir}/log" 2>&1; then status=1; else grep -qF -- "${message}" "${dir}/log" || status=1; fi
  report "${name}" "${status}" "${dir}/log"
}
same() { # NAME EXPECTED FOUND
  if [ "$2" != "$3" ]; then echo "     wanted '$2', found '$3'"; fi
  report "$1" "$([ "$2" = "$3" ]; echo $?)"
}
value() { sed -n "s/^$1=//p" "${dir}/log"; }

# ---------------------------------------------------------------------------------------------------------------------
# Keys, places, and a repository with a history

make_key() { # NAME
  mkdir "${dir}/keys-$1"
  gpg --homedir "${dir}/gnupg" --batch --quiet --passphrase '' --quick-generate-key "$1" rsa3072 sign 1d 2> /dev/null
  gpg --homedir "${dir}/gnupg" --batch --with-colons --list-keys "$1" | awk -F: '$1 == "fpr" { print $10; exit }' \
    > "${dir}/keys-$1/fingerprint"
  gpg --homedir "${dir}/gnupg" --batch --armor --export "$1" > "${dir}/keys-$1/key.asc"
  gpg --homedir "${dir}/gnupg" --batch --armor --export-secret-keys "$1" > "${dir}/secret-$1"
}
mkdir -m 0700 "${dir}/gnupg"
make_key right
make_key wrong
keys=${dir}/keys-right
# A file with a second key, of which only the first may sign.
mkdir "${dir}/keys-both"
cat "${keys}/key.asc" "${dir}/keys-wrong/key.asc" > "${dir}/keys-both/key.asc"
cp "${keys}/fingerprint" "${dir}/keys-both/"

public=${dir}/storage/public
mkdir -p "${dir}/tls" "${dir}/store" "${public}"
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 2 -subj /CN=test-ca \
  -keyout "${dir}/tls/ca.key" -out "${dir}/tls/ca.crt" 2> /dev/null
openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj /CN=127.0.0.1 \
  -keyout "${dir}/tls/server.key" -out "${dir}/tls/server.csr" 2> /dev/null
openssl x509 -req -in "${dir}/tls/server.csr" -CA "${dir}/tls/ca.crt" -CAkey "${dir}/tls/ca.key" -CAcreateserial -days 2 \
  -extfile <(echo "subjectAltName=IP:127.0.0.1") -out "${dir}/tls/server.crt" 2> /dev/null
# curl reads the first, oras the second.
export CURL_CA_BUNDLE=${dir}/tls/ca.crt SSL_CERT_FILE=${dir}/tls/ca.crt

# Everybody can read, and 'user' can write. The password is s3cr3t-passw0rd.
# shellcheck disable=SC2016
echo 'user:$2b$05$abcdefghijklmnopqrstuuaqK2GzvvdzpyGxNlESsA0MPDBr3z0XK' > "${dir}/htpasswd"
cat > "${dir}/zot.json" << 'JSON'
{"distSpecVersion": "1.1.1", "storage": {"rootDirectory": "/store", "gc": false}, "log": {"level": "error"},
 "http": {"address": "0.0.0.0", "port": "5000", "tls": {"cert": "/tls/server.crt", "key": "/tls/server.key"},
  "auth": {"htpasswd": {"path": "/htpasswd"}},
  "accessControl": {"repositories": {"**": {"anonymousPolicy": ["read"], "defaultPolicy": ["read", "create", "update"]}}}}}
JSON
docker run -d --name "${container}" --memory=512m --pids-limit=128 --user "$(id -u):$(id -g)" -p 127.0.0.1::5000 \
  -v "${dir}/store:/store" -v "${dir}/tls:/tls:ro" -v "${dir}/htpasswd:/htpasswd:ro" \
  -v "${dir}/zot.json:/etc/zot/config.json:ro" "${image}" > /dev/null
# By this address, because oras speaks plain HTTP with localhost.
registry=127.0.0.1:$(docker port "${container}" 5000 | sed 's/.*://')/netdata/agent
python3 -I "${tests}/files.py" "${public}" "${dir}/tls/server.crt" "${dir}/tls/server.key" "${dir}/port" &
files_pid=$!
for _ in $(seq 100); do
  [ -s "${dir}/port" ] && curl -s -o /dev/null "https://${registry%%/*}/v2/" && break
  sleep 0.1
done
files=127.0.0.1:$(< "${dir}/port")/netdata/agent
# A bucket is not like a directory: what is not there is no error, for example. Its server keeps nothing in memory, because
# this test changes the files too. With 0 instead of 1ms it hangs when files arrive at the same time.
rclone serve s3 "${dir}/storage" --config /dev/null --addr 127.0.0.1:0 --auth-key key,secret --dir-cache-time 1ms \
  > "${dir}/storage.log" 2>&1 &
storage_pid=$!
for _ in $(seq 100); do
  endpoint=$(sed -n 's|.*\(http://127.0.0.1:[0-9]*\).*|\1|p' "${dir}/storage.log" | head -1)
  [ -z "${endpoint}" ] || break
  sleep 0.1
done
export RCLONE_CONFIG=/dev/null RCLONE_CONFIG_R2_TYPE=s3 RCLONE_CONFIG_R2_PROVIDER=Cloudflare RCLONE_CONFIG_R2_REGION=auto \
  RCLONE_CONFIG_R2_NO_CHECK_BUCKET=true RCLONE_CONFIG_R2_ENDPOINT="${endpoint}" RCLONE_CONFIG_R2_ACCESS_KEY_ID=key \
  RCLONE_CONFIG_R2_SECRET_ACCESS_KEY=secret
# The jobs have this for all of their scripts. Only those that write may use it.
export STORAGE=r2:nowhere

# What the scripts read of a checkout. nd-manager trusts the key of this test.
repo=${dir}/repo
mkdir "${repo}"
(cd "${real}" && tar -c .github/scripts/agent-release .github/scripts/gen-matrix-static.py .github/data packaging/oci \
  src/crates/nd-manager/{policy.json,keys,src/package.rs,src/configuration.rs}) | tar -x -C "${repo}"
scripts=${repo}/.github/scripts/agent-release
sed -i "s/\"[0-9A-F]\{40\}\"/\"$(< "${keys}/fingerprint")\"/" "${repo}/src/crates/nd-manager/src/package.rs"
cp "${keys}/key.asc" "${repo}/src/crates/nd-manager/keys/netdatabot.asc"
in_repo() { git -C "${repo}" -c user.name=test -c user.email=test@example.com -c commit.gpgsign=false "$@"; }
in_repo init -q -b master
push() { in_repo update-ref refs/remotes/origin/master HEAD; }
commit() { # VERSION
  echo "$1" > "${repo}/packaging/version"
  in_repo add -A
  in_repo commit -q --allow-empty -m "$1"
  push
}
back() { # COMMIT: the version there is 3.0.0
  in_repo update-ref refs/heads/master "$1"
  echo v3.0.0 > "${repo}/packaging/version"
  in_repo add -A
  push
}
reads() { # REPOSITORY: where nd-manager looks for releases
  sed -i "s|^const SOURCE: &str = .*|const SOURCE: \&str = \"$1\";|" "${repo}/src/crates/nd-manager/src/configuration.rs"
}
reads "${files}"
commit v2.14.0
commit v3.0.0

# ---------------------------------------------------------------------------------------------------------------------
# The steps, with the arguments of the workflow

plan() { # OUT NAME=VALUE...
  rm -rf "$1"
  "${scripts}/plan.sh" "$1" event=workflow_dispatch project=netdata/netdata type=release "registry=${files}" \
    storage=r2:public created=1800000000 publish=true "${@:2}"
}
build() { # OUT VERSION
  local platform processor=0 processors=(x86_64 aarch64 armv7l) digests=()
  mkdir -p "$1"
  for platform in linux/amd64 linux/arm64 linux/arm/v7; do
    python3 -I "${tests}/make-tree.py" "${platform}" "$1/tree-${processors[processor]}" "$2"
    "${scripts}/archive.sh" "${tool}" "${processors[processor]}" "$1/tree-${processors[processor]}" "$2" \
      "$(in_repo rev-parse HEAD)" 1 "$1/archives-${processors[processor]}" >> "$1/outputs" 2> /dev/null
    processor=$((processor + 1))
  done
  mapfile -t digests < "$1/outputs"
  printf '%s\n' "${digests[@]}" | jq -R 'split("=") | {(.[0]): .[1]}' | jq -s add > "$1/digests.json"
}
all="x86_64 aarch64 armv7l"
combine() { # BUILD PLAN CREATED OUT [DIGESTS [PROCESSORS [MODE]]]
  "${scripts}/combine.sh" "${tool}" "${7:-release}" "${6:-${all}}" "${5:-$(< "$1/digests.json")}" "$3" "$2" "$1" "$4"
}
# The lines of the workflow itself, because the job that signs has no checkout.
python3 -I - "${real}/.github/workflows/agent-release.yml" > "${dir}/sign.sh" << 'PYTHON'
import sys, yaml
steps = yaml.safe_load(open(sys.argv[1]))['jobs']['sign']['steps']
print(next(step['run'] for step in steps if step['name'] == 'Sign'))
PYTHON
sign() { # OUT DOCUMENT DIGEST KEY [MODE]: OUT gets 'document' and 'signature'
  mkdir -p "$1/document"
  cp "$2" "$1/document/release.json"
  (cd "$1" && MODE=${5:-release} DIGEST=$3 FINGERPRINT=$(< "${dir}/keys-$4/fingerprint") KEY=$(< "${dir}/secret-$4") \
    bash "${dir}/sign.sh")
}
finish() { # OUT BUILD DOCUMENT DIGEST SIGNATURE [KEYS [PROCESSORS [MODE]]]
  "${scripts}/finish.sh" "${tool}" "${8:-release}" "${7:-${all}}" "$3" "$4" "$5" "${6:-${keys}}" "$2" "$1"
}
# From a build to release.tar in OUT.
make_release() { # OUT BUILD PLAN CREATED
  local digest
  mkdir "$1"
  digest=$(combine "$2" "$3" "$4" "$1/release.json" 2> "${dir}/combine.log" | sed -n 's/^digest=//p')
  sign "$1/signed" "$1/release.json" "${digest}" right > /dev/null 2>&1
  finish "$1/out" "$2" "$1/release.json" "${digest}" "$1/signed/signature/release.json.sig"
}

export REGISTRY_USER=user REGISTRY_PASSWORD=s3cr3t-passw0rd
publish() { "${scripts}/publish.sh" "$1" "${4:-${keys}}" "$2" "$3"; }
channel() { "${scripts}/channel.sh" "$1" "$2" "${keys}" "$3" "$4"; }
tag() { # PUBLIC_REPOSITORY TAG: its digest
  curl -s -f -H 'Accept: application/vnd.oci.image.index.v1+json' "https://${1%%/*}/v2/${1#*/}/manifests/$2" | sha256sum |
    sed 's/^/sha256:/; s/ .*//; s/.*e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855.*/nothing/'
}

# ---------------------------------------------------------------------------------------------------------------------

echo "== plan"
a=${dir}/a b=${dir}/b
refused "the first release has to be announced" "no release before v3.0.0 was published" plan "${a}-plan" version=3.0.0
works "the first release" plan "${a}-plan" version=3.0.0 first=true
same "it is for users" "release true v3.0.0 stable 19 ${all// /,}" \
  "$(value mode) $(value publish) $(value version) $(value channel) $(value level) $(
    tr ' ' '\n' <<< "$(value processors)" | sort | tr '\n' ' ' | sed 's/^aarch64 armv7l x86_64 $/x86_64,aarch64,armv7l/')"
same "there is none for ARMv6" "aarch64 armv7l x86_64" "$(jq -r '[.include[].arch] | sort | join(" ")' <<< "$(value trees)")"
same "the key is that of nd-manager" "$(< "${keys}/fingerprint")" "$(value fingerprint)"
not_published() { # NAME ARGUMENT...
  works "$1" plan "${dir}/plan" version=3.0.0 publish= "${@:2}"
  same "... publishes nothing" "trial false" "$(value mode) $(value publish)"
}
not_published "nobody who asks for it"
not_published "a caller who does not want it" publish=false
not_published "without a registry" registry=
not_published "another repository" project=somebody/netdata
not_published "a pull request" event=pull_request type= version=
same "... and builds one processor" "x86_64 9" "$(value processors) $(value level)"
not_published "a push" event=push type= version=
same "... builds all of them" "3 9" "$(value processors | wc -w) $(value level)"
refused "nothing is left out silently: no registry" "was to be published" plan "${dir}/plan" version=3.0.0 registry=
refused "nothing is left out silently: another repository" "was to be published" plan "${dir}/plan" version=3.0.0 project=somebody/netdata
refused "a registry that nd-manager does not know" "nd-manager looks for releases in" plan "${dir}/plan" version=3.0.0 first=true registry=localhost:1/x
refused "no storage" "nothing says how to write there" plan "${dir}/plan" version=3.0.0 first=true storage=
refused "another version than the source" "packaging/version has v3.0.0" plan "${dir}/plan" version=3.0.1 first=true
refused "a nightly that is none" "is not a nightly" plan "${dir}/plan" type=nightly version=nightly first=true
touch "${public}/broken"
commit v3.0.1
refused "a registry that fails is not one without releases" "answers with 403" plan "${dir}/plan" version=3.0.1 first=true
rm "${public}/broken"
back HEAD^
commit v2.15.0
refused "an older version than 3" "was to be published" plan "${dir}/plan" version=2.15.0
not_published "a trial of an older version than 3" version=2.15.0
same "... and has a name that the packages can have" "v3.0.0-0-nightly stable" "$(value version) $(value channel)"
commit v2.14.0-7-nightly
not_published "a nightly before version 3" type=nightly version=nightly
same "... has such a name too" "v3.0.0-7-nightly nightly" "$(value version) $(value channel)"
back HEAD^^
in_repo update-ref refs/remotes/origin/master HEAD^
in_repo update-ref refs/remotes/origin/v3.0-mine HEAD
refused "a commit of somebody's own" "neither on master nor on the branch of a release" plan "${dir}/plan" version=3.0.0 first=true
in_repo update-ref refs/remotes/origin/v3.0 HEAD
works "... and on the branch of a release" plan "${dir}/plan" version=3.0.0 first=true
in_repo update-ref -d refs/remotes/origin/v3.0
in_repo update-ref -d refs/remotes/origin/v3.0-mine
push

echo "== combine"
build "${a}" v3.0.0
reported=$(< "${a}/digests.json")
refused "a processor without a digest" "the job that built for armv7l has reported no digest" \
  combine "${a}" "${a}-plan" 1800000000 "${dir}/x.json" "$(jq '.["digest-armv7l"] = ""' <<< "${reported}")"
refused "a job that never ran" "the job that built for aarch64 has reported no digest" \
  combine "${a}" "${a}-plan" 1800000000 "${dir}/x.json" "$(jq 'del(.["digest-aarch64"])' <<< "${reported}")"
refused "a processor that nobody mentions" "linux/arm/v7: its archives are missing" \
  combine "${a}" "${a}-plan" 1800000000 "${dir}/x.json" "" "x86_64 aarch64"
refused "a wrong digest" "which no build has reported" \
  combine "${a}" "${a}-plan" 1800000000 "${dir}/x.json" "$(jq '.["digest-x86_64"] |= sub("sha256:.{4}"; "sha256:0000")' <<< "${reported}")"
cp -R "${a}" "${dir}/changed"
python3 -I "${tests}/make-tree.py" linux/amd64 "${dir}/changed/tree-x86_64" "somebody else's"
rm -r "${dir}/changed/archives-x86_64"
"${scripts}/archive.sh" "${tool}" x86_64 "${dir}/changed/tree-x86_64" v3.0.0 "$(in_repo rev-parse HEAD)" 1 \
  "${dir}/changed/archives-x86_64" > /dev/null 2>&1
refused "archives that somebody replaced" "which no build has reported" combine "${dir}/changed" "${a}-plan" 1800000000 "${dir}/x.json"
mkdir "${dir}/empty"
refused "a plan without the release before" "which release came before" combine "${a}" "${dir}/empty" 1800000000 "${dir}/x.json"
same "none of them wrote a document" "" "$(ls "${dir}"/x.json* 2> /dev/null)"
works "all processors" combine "${a}" "${a}-plan" 1800000000 "${a}/release.json"
document=$(value digest)

echo "== sign and finish"
jq '.oldest_rollback = "v3.0.0"' "${a}/release.json" > "${dir}/changed.json"
refused "a document that changed on the way" "computed checksum did NOT match" sign "${dir}/s1" "${dir}/changed.json" "${document}" right
same "... has no signature" "" "$(find "${dir}/s1" -name '*.sig*')"
refused "no digest" "no properly formatted" sign "${dir}/s2" "${a}/release.json" "" right
same "... no signature" "" "$(find "${dir}/s2" -name '*.sig*')"
works "the document of combine" sign "${dir}/s3" "${a}/release.json" "${document}" right
right=${dir}/s3/signature/release.json.sig
same "a release has no key next to it" "release.json.sig" "$(ls "${dir}/s3/signature")"
works "another key signs it" sign "${dir}/s4" "${a}/release.json" "${document}" wrong
refused "finish with the wrong key" "is not a key of Netdata" finish "${dir}/f1" "${a}" "${a}/release.json" "${document}" "${dir}/s4/signature/release.json.sig"
refused "finish with a changed document" "digest" finish "${dir}/f2" "${a}" "${dir}/changed.json" "${document}" "${right}"
works "finish" finish "${a}/out" "${a}" "${a}/release.json" "${document}" "${right}"
same "every processor has a file" "$(for arch in aarch64 armv7l x86_64; do echo "netdata-release-${arch}-v3.0.0.tar"; done)" \
  "$(ls "${a}/out/files")"
for arch in x86_64 armv7l; do
  mkdir "${dir}/file-${arch}"
  tar -x -f "${a}/out/files/netdata-release-${arch}-v3.0.0.tar" -C "${dir}/file-${arch}"
  same "... with the signed document" "${document}" "$(cd "${dir}/file-${arch}/blobs/sha256" && ls -d "${document#sha256:}" | sed 's/^/sha256:/')"
done
digests() { jq -r '.components[].digest[7:]' "${a}/archives-$1/platform.json" | sort; }
blobs=$(ls "${dir}/file-x86_64/blobs/sha256")
same "... with all that is for it" "" "$(comm -13 <(echo "${blobs}") <(digests x86_64))"
others=$(comm -13 <(digests x86_64) <(digests aarch64))
same "... and nothing else" "0 of many" "$(comm -12 <(echo "${blobs}") <(echo "${others}") | wc -l) of $([ -z "${others}" ] || echo many)"
one=$(jq '{"digest-x86_64": .["digest-x86_64"]}' <<< "${reported}")
works "a trial with one processor" combine "${a}" "${a}-plan" 1800000000 "${dir}/trial.json" "${one}" x86_64 trial
trial=$(value digest)
works "... with a key of its own" sign "${dir}/s5" "${dir}/trial.json" "${trial}" right trial
works "... can be finished" finish "${dir}/f3" "${a}" "${dir}/trial.json" "${trial}" "${dir}/s5/signature/release.json.sig" "${dir}/s5/signature" x86_64 trial
refused "... but is no release" "is not a key of Netdata" finish "${dir}/f4" "${a}" "${dir}/trial.json" "${trial}" "${dir}/s5/signature/release.json.sig" "${keys}" x86_64 trial
works "a trial with the real key" sign "${dir}/s6" "${dir}/trial.json" "${trial}" right
refused "... is not one either" "partial" finish "${dir}/f5" "${a}" "${dir}/trial.json" "${trial}" "${dir}/s6/signature/release.json.sig" "${keys}" x86_64

# The same document with another signature, as after a repeated job. A signature has the second in which it was made.
sleep 1
sign "${dir}/s7" "${a}/release.json" "${document}" right > /dev/null 2>&1
finish "${dir}/again" "${a}" "${a}/release.json" "${document}" "${dir}/s7/signature/release.json.sig"
# The same version from another run.
make_release "${dir}/other" "${a}" "${a}-plan" 1800000001
# Signed by somebody else.
finish "${dir}/foreign" "${a}" "${a}/release.json" "${document}" "${dir}/s4/signature/release.json.sig" "${dir}/keys-wrong"

# One that kills the script after the first files have arrived.
mkdir "${dir}/killers"
cat > "${dir}/killers/rclone" << END
#!/bin/bash
[ "\$1" != copy ] || [ ! -e "${dir}/arrived" ] || kill -9 \$PPID
[ "\$1" != copy ] || touch "${dir}/arrived"
exec "$(command -v rclone)" "\$@"
END
cat > "${dir}/killers/oras" << END
#!/bin/bash
if [ "\$1" = cp ]; then
  part=\$(jq -r .manifests[3].digest "${a}/out/layout/blobs/sha256/"\$(jq -r '.manifests[0].digest[7:]' "${a}/out/layout/index.json"))
  "$(command -v oras)" cp --to-registry-config "${dir}/killers/login" --from-oci-layout "${a}/out/layout@\${part}" "${registry}" && touch "${dir}/arrived"
  kill -9 \$PPID
fi
exec "$(command -v oras)" "\$@"
END
chmod +x "${dir}"/killers/*
printf 'user:s3cr3t-passw0rd' | base64 | jq -R "{auths: {\"${registry%%/*}\": {auth: .}}}" > "${dir}/killers/login"
killed() { # REPOSITORY STORAGE
  rm -f "${dir}/arrived"
  PATH="${dir}/killers:${PATH}" "${scripts}/publish.sh" "${a}/out/release.tar" "${keys}" "$1" "$2"
}

for way in registry files; do
  if [ ${way} = registry ]; then place=${registry} storage=registry; else place=${files} storage=r2:public; fi
  reads "${place}"
  echo "== publish: ${way}"
  refused "a channel before the version" "v3.0.0 is not published" channel v3.0.0 "sha256:$(printf '0%.0s' {1..64})" "${place}" "${storage}"
  same "... there is no channel" nothing "$(tag "${place}" stable)"
  refused "a release with the wrong key" "the signature of the release is not valid" publish "${dir}/foreign/release.tar" "${place}" "${storage}"
  refused "... also if the file with the key has that too" "the release is signed with another key" \
    publish "${dir}/foreign/release.tar" "${place}" "${storage}" "${dir}/keys-both"
  same "... is not there" nothing "$(tag "${place}" v3.0.0)"
  killed "${place}" "${storage}" > "${dir}/log" 2>&1 || true
  same "killed after the first files" "there, but nothing" "$([ ! -e "${dir}/arrived" ] || echo there), but $(tag "${place}" v3.0.0)"
  works "publish again" publish "${a}/out/release.tar" "${place}" "${storage}"
  digest=$(value digest)
  same "the version" "$(jq -r '.manifests[0].digest' "${a}/out/layout/index.json") ${digest}" "${digest} $(tag "${place}" v3.0.0)"
  works "read it back" "${scripts}/read-back.sh" "${a}/out/release.tar" "${keys}" "${place}" "${digest}"
  same "no channel has it yet" nothing "$(tag "${place}" stable)"
  works "the same document again" publish "${dir}/again/release.tar" "${place}" "${storage}"
  same "... keeps the first signature" "${digest} ${digest}" "$(value digest) $(tag "${place}" v3.0.0)"
  works "... and is what was built" "${scripts}/read-back.sh" "${dir}/again/release.tar" "${keys}" "${place}" "${digest}"
  refused "another document" "v3.0.0 was published before, and is another release" publish "${dir}/other/out/release.tar" "${place}" "${storage}"
  same "... changes nothing" "${digest}" "$(tag "${place}" v3.0.0)"
  refused "read back another document" "the published release has another document" "${scripts}/read-back.sh" "${dir}/other/out/release.tar" "${keys}" "${place}" "${digest}"
  refused "a channel with another digest" "is not sha256:" channel v3.0.0 "sha256:$(printf '0%.0s' {1..64})" "${place}" "${storage}"
  works "the channel" channel v3.0.0 "${digest}" "${place}" "${storage}"
  same "... has the version" "${digest}" "$(tag "${place}" stable)"
  works "the channel again" channel v3.0.0 "${digest}" "${place}" "${storage}"

  # The next release, whose plan finds the first one.
  commit v3.0.1
  works "the plan of the next release" plan "${b}-plan" version=3.0.1 "registry=${place}"
  same "... knows the release before" v3.0.0 "$(value previous)"
  refused "... which was not the first" "so this is not the first release" plan "${dir}/plan" version=3.0.1 "registry=${place}" first=true
  if [ ! -d "${b}" ]; then
    build "${b}" v3.0.1
    make_release "${b}/release" "${b}" "${b}-plan" 1800000002
  fi
  works "publish it" publish "${b}/release/out/layout" "${place}" "${storage}"
  next=$(value digest)
  works "give it to the channel" channel v3.0.1 "${next}" "${place}" "${storage}"
  works "an older one comes late" channel v3.0.0 "${digest}" "${place}" "${storage}"
  same "... and the channel stays" "${next}" "$(tag "${place}" stable)"
  works "download a release" "${scripts}/get-release.sh" "${place}" v3.0.1 "${keys}" "${dir}/downloaded-${way}"
  # Its version is there already, but this commit did not bring it.
  in_repo commit -q --allow-empty -m "another change"
  push
  refused "a version of an earlier commit" "v3.0.1 belongs to an earlier commit" plan "${dir}/plan" version=3.0.1 "registry=${place}"
  back HEAD~2
done

echo "== nightly"
# The tenth is newer than the ninth, whatever the alphabet says.
for n in 9 10; do
  # Never published, so the tenth comes after the ninth.
  [ ${n} -eq 9 ] || commit v3.0.2
  commit "v3.0.1-${n}-nightly"
  works "the plan of nightly ${n}" plan "${dir}/night-${n}-plan" type=nightly version=nightly
  same "... is for users" "release nightly v3.0.1-${n}-nightly" "$(value mode) $(value channel) $(value version)"
  [ ${n} -eq 9 ] || same "... and goes back to the ninth" v3.0.1-9-nightly "$(value previous)"
  build "${dir}/night-${n}" "v3.0.1-${n}-nightly"
  make_release "${dir}/night-${n}/release" "${dir}/night-${n}" "${dir}/night-${n}-plan" "18000001${n}"
  works "publish it" publish "${dir}/night-${n}/release/out/layout" "${files}" r2:public
  declare "night${n}=$(value digest)"
done
works "the ninth for the channel" channel v3.0.1-9-nightly "${night9:?}" "${files}" r2:public
works "the tenth" channel v3.0.1-10-nightly "${night10:?}" "${files}" r2:public
works "the ninth again" channel v3.0.1-9-nightly "${night9}" "${files}" r2:public
same "... and the channel stays" "${night10}" "$(tag "${files}" nightly)"
same "nightlies do not move the other channel" "${next}" "$(tag "${files}" stable)"
back HEAD~3

echo "== damage"
# A signed release of another version in its place, and one that somebody else signed.
manifests=${public}/v2/netdata/agent/manifests
cp "${manifests}/v3.0.0" "${dir}/keep"
cp "${manifests}/v3.0.1" "${manifests}/v3.0.0"
commit v3.0.1
refused "the plan finds another version" "this is release 'v3.0.1', and not v3.0.0" plan "${dir}/plan" version=3.0.1
refused "a channel with another version" "this is release 'v3.0.1', and not v3.0.0" channel v3.0.0 "${next}" "${files}" r2:public
cp "${dir}/keep" "${manifests}/v3.0.0"
rm -rf "${dir}/theirs"
publish "${dir}/foreign/release.tar" "${files%/*}/foreign" r2:public "${dir}/keys-wrong" > /dev/null 2>&1
cp "${public}/v2/netdata/foreign/manifests/"* "${manifests}/"
cp "${public}/v2/netdata/foreign/blobs/"* "${public}/v2/netdata/agent/blobs/"
refused "the plan finds a wrong signature" "the signature of the release is not valid" plan "${dir}/plan" version=3.0.1
refused "publish finds a wrong signature" "the signature of the release is not valid" publish "${a}/out/release.tar" "${files}" r2:public
cp "${dir}/keep" "${manifests}/v3.0.0"
archive=$(jq -r '.components.go.platforms["linux/arm64"].digest' "${a}/release.json")
echo damaged >> "${public}/v2/netdata/agent/blobs/${archive}"
refused "read back a damaged archive" "has something else as blobs/${archive}" \
  "${scripts}/read-back.sh" "${a}/out/release.tar" "${keys}" "${files}" "${digest}"
rm "${public}/v2/netdata/agent/blobs/${archive}"
refused "read back without an archive" "lacks blobs/${archive}" \
  "${scripts}/read-back.sh" "${a}/out/release.tar" "${keys}" "${files}" "${digest}"
REGISTRY_PASSWORD=wrong refused "a wrong password" "401" \
  publish "${b}/release/out/layout" "${registry%/*}/new" registry

echo "${failed} failed"
[ "${failed}" -eq 0 ]
