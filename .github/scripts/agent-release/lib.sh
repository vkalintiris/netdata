# shellcheck shell=bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# What the scripts of agent-release.yml share. They source this file.
#
# These functions read releases as clients do, over HTTPS and without a login. If a script sets STORAGE, they read the storage
# itself, where an old copy cannot hide what was published a moment ago.

# The jobs have it in their environment, but only the scripts that write may read there.
STORAGE=

fail() {
  echo "::error::$*" >&2
  exit 1
}

# For the workflow, and for whoever runs a script alone.
output() { # NAME VALUE
  echo "$1=$2" >> "${GITHUB_OUTPUT:-/dev/stdout}"
}

# The directory goes when the script ends.
make_scratch() {
  scratch=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/agent-release.XXXXXX")
  trap 'rm -rf "${scratch}"' EXIT
  trap 'exit 1' INT TERM
}

digest_of() { # FILE
  local sum
  sum=$(sha256sum < "$1")
  echo "sha256:${sum%% *}"
}

is_digest() { [[ $1 =~ ^sha256:[0-9a-f]{64}$ ]]; }
is_version() { [[ $1 =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9]+-nightly)?$ ]]; }
channel_of() { # VERSION
  if [[ $1 == *-nightly ]]; then echo nightly; else echo stable; fi
}

# What a release calls the processor that uname -m prints.
platform_of() { # ARCH
  case $1 in
    x86_64) echo linux/amd64 ;;
    aarch64) echo linux/arm64 ;;
    armv7l) echo linux/arm/v7 ;;
    armv6l) echo linux/arm/v6 ;;
    *) fail "there are no releases for the processor '$1'" ;;
  esac
}

# KEYS is a directory with 'key.asc' and 'fingerprint': see trusted-key.sh.
check_signature() { # DOCUMENT SIGNATURE KEYS
  local home fingerprint status
  home=$(mktemp -d "${scratch}/gnupg.XXXXXX")
  fingerprint=$(< "$3/fingerprint")
  [[ ${fingerprint} =~ ^[0-9A-F]{40}$ ]] || fail "'${fingerprint}' is not a fingerprint"
  gpg --homedir "${home}" --batch --quiet --import "$3/key.asc" || fail "cannot read the key in $3"
  status=$(gpg --homedir "${home}" --batch --status-fd 1 --verify "$2" "$1" 2> /dev/null) ||
    fail "the signature of the release is not valid"
  # The first is the key that signed, the last its primary key. nd-manager accepts no subkeys.
  grep -q "^\[GNUPG:\] VALIDSIG ${fingerprint} .* ${fingerprint}\$" <<< "${status}" || fail "the release is signed with another key"
}

NOTHING=44
INDEX=application/vnd.oci.image.index.v1+json
MANIFEST=application/vnd.oci.image.manifest.v1+json

# One request. Returns NOTHING if there is no such file, so that nobody takes an error of the network for that.
request() { # PATH OUT
  local url="https://${REPOSITORY%%/*}/v2/${REPOSITORY#*/}/$1" code status=0
  if [ -n "${STORAGE:-}" ]; then
    rclone cat "${STORAGE}/v2/${REPOSITORY#*/}/$1" > "$2" 2> "${scratch}/rclone.log" || status=$?
    case ${status} in
      # For what is not in a bucket, rclone only prints nothing. No file of a release is empty.
      0) if [ -s "$2" ]; then return 0; else return ${NOTHING}; fi ;;
      # No such directory, and no such file.
      3 | 4) return ${NOTHING} ;;
    esac
    cat "${scratch}/rclone.log" >&2
    fail "cannot read $1 in the storage"
  fi
  for _ in 1 2; do
    code=$(curl --silent --show-error --location --proto '=https' --retry 5 --connect-timeout 20 --max-time 1800 \
      --header "Accept: ${INDEX}, ${MANIFEST}, */*;q=0.1" ${TOKEN:+--header "Authorization: Bearer ${TOKEN}"} \
      --dump-header "${scratch}/headers" --output "$2" --write-out '%{http_code}' "${url}") || fail "cannot reach ${url}"
    [ "${code}" = 401 ] || break
    get_token
  done
  case ${code} in
    200) return 0 ;;
    404) return ${NOTHING} ;;
    *) fail "${url} answers with ${code}" ;;
  esac
}

# Many registries want a token even from those who have no login.
get_token() {
  local challenge realm name value query=()
  challenge=$(tr -d '\r' < "${scratch}/headers" | sed -n 's/^www-authenticate: *bearer *//Ip' | tail -1)
  realm=$(sed -n 's/.*realm="\([^"]*\)".*/\1/p' <<< "${challenge}")
  [[ ${realm} == https://* ]] || fail "${REPOSITORY} cannot be read without a login"
  for name in service scope; do
    value=$(sed -n "s/.*${name}=\"\([^\"]*\)\".*/\1/p" <<< "${challenge}")
    [ -z "${value}" ] || query+=(--data-urlencode "${name}=${value}")
  done
  TOKEN=$(curl --silent --show-error --fail --get --proto '=https' --retry 5 "${query[@]}" "${realm}" |
    jq -re '.token // .access_token') || fail "${realm} gives no token"
}

# One file by its digest.
get_blob() { # KIND DIGEST OUT
  is_digest "$2" || fail "'$2' is not a digest"
  request "$1/$2" "$3" || fail "${REPOSITORY} lacks $1/$2"
  [ "$(digest_of "$3")" = "$2" ] || fail "${REPOSITORY} has something else as $1/$2"
}

# The document of a release, its signature and its index. Checks neither the signature nor which release it is.
get_document() { # REFERENCE OUT
  local manifest
  mkdir -p "$2"
  request "manifests/$1" "$2/index.json" || return
  manifest=$(jq -re '[.manifests[] | select(.annotations["cloud.netdata.release"])] | if length == 1 then .[0].digest else empty end' \
    "$2/index.json") || fail "$1 in ${REPOSITORY} is not a release"
  get_blob manifests "${manifest}" "$2/manifest.json"
  get_blob blobs "$(layer application/vnd.netdata.release.v1+json "$2/manifest.json")" "$2/release.json"
  get_blob blobs "$(layer application/pgp-signature "$2/manifest.json")" "$2/release.json.sig"
}

layer() { # TYPE MANIFEST
  jq -re --arg type "$1" '[.layers[] | select(.mediaType == $type)] | if length == 1 then .[0].digest else empty end' "$2" ||
    fail "the release has no layer $1"
}

# A signed release of another version may have been put in its place.
check_document() { # DIRECTORY VERSION KEYS
  local found
  check_signature "$1/release.json" "$1/release.json.sig" "$3"
  found=$(jq -r 'select(.type == "netdata-release") | .version' "$1/release.json")
  [ "${found}" = "$2" ] || fail "this is release '${found}', and not $2"
}

# From a directory or a tar file to the names of its files: 'layout', 'version', 'index'.
open_layout() { # RELEASE
  layout=$1
  if [ ! -d "${layout}" ]; then
    layout=${scratch}/layout
    mkdir "${layout}"
    tar -x -f "$1" -C "${layout}"
  fi
  [ "$(jq '.manifests | length' "${layout}/index.json")" = 1 ] || fail "$1 does not have exactly one release"
  version=$(jq -re '.manifests[0].annotations["org.opencontainers.image.ref.name"]' "${layout}/index.json")
  index=$(jq -re '.manifests[0].digest' "${layout}/index.json")
  is_version "${version}" || fail "'${version}' is not a version"
  is_digest "${index}" || fail "'${index}' is not a digest"
}

blob() { # DIGEST: its file in the layout
  is_digest "$1" || fail "'$1' is not a digest"
  echo "${layout}/blobs/sha256/${1#sha256:}"
}

# The same files as get_document.
open_document() { # OUT
  local manifest
  mkdir -p "$1"
  cp "$(blob "${index}")" "$1/index.json"
  manifest=$(jq -re '.manifests[] | select(.annotations["cloud.netdata.release"]).digest' "$1/index.json")
  cp "$(blob "${manifest}")" "$1/manifest.json"
  cp "$(blob "$(layer application/vnd.netdata.release.v1+json "$1/manifest.json")")" "$1/release.json"
  cp "$(blob "$(layer application/pgp-signature "$1/manifest.json")")" "$1/release.json.sig"
}

# Sets 'login', the options of oras. The password is in a file only until the script ends.
log_in() {
  login=(--registry-config "${scratch}/login.json")
  echo '{}' > "${scratch}/login.json"
  [ -n "${REGISTRY_USER:-}" ] || return 0
  printf '%s' "${REGISTRY_PASSWORD:?}" |
    oras login "${login[@]}" --username "${REGISTRY_USER}" --password-stdin "${REPOSITORY%%/*}" > /dev/null ||
    fail "the registry refuses the login"
}

# A tag in the storage. It may change, so nobody may keep it for long.
store_tag() { # INDEX TAG
  rclone copyto --ignore-times --header-upload "Content-Type: ${INDEX}" --header-upload "Cache-Control: public, max-age=60" \
    "$1" "${STORAGE}/v2/${REPOSITORY#*/}/manifests/$2"
}
