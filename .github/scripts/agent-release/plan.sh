#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Decides what a run of agent-release.yml builds, and whether it may publish that. The checkout needs its history.
#
# usage: plan.sh OUT NAME=VALUE...
#   OUT         a new directory: 'previous.json' and 'previous-components.json', or the empty file 'first-release'
#   event=      the event that started the run
#   project=    the repository on GitHub
#   type=       'release' or 'nightly', of a run that was started by hand or by release.yml
#   version=    '3.0.0' or 'v3.0.0' for a release, 'nightly' for a nightly
#   created=    when the run was started, in seconds since 1970. The same in all attempts of a run
#   registry=   where clients find the releases, such as registry.example.com/netdata/agent. Empty as long as there is none
#   storage=    how to write there: 'registry', or a directory for rclone such as r2:bucket
#   first=      'true' if there is no release before this one
#   publish=    'true' if the run is meant to publish. It then fails if it cannot
#
# Outputs: mode (release or trial), publish (true or false), version, channel, commit, created, level, processors, trees (a
# matrix), previous (a version, or nothing) and fingerprint.

set -euo pipefail
. "$(dirname "$0")/lib.sh"

usage="usage: plan.sh OUT NAME=VALUE..."
out=${1:?${usage}}
shift
declare -A given=([event]='' [project]='' [type]='' [version]='' [created]='' [registry]='' [storage]='' [first]='' [publish]='')
for argument in "$@"; do
  name=${argument%%=*}
  [[ -v given[${name}] ]] || fail "${usage}"
  given[${name}]=${argument#*=}
done
scripts=$(realpath "$(dirname "$0")")
cd "${scripts}/../../.."
make_scratch
[[ ${out} == /* ]] || out=${OLDPWD}/${out}
mkdir "${out}"

[[ ${given[created]} =~ ^[1-9][0-9]*$ ]] || fail "'${given[created]}' is not a time"
version=$(< packaging/version)
is_version "${version}" || fail "packaging/version has '${version}', which is not a version"
commit=$(git rev-parse HEAD)

# Whether this run is for users.
publish=false
if [ "${given[event]}" = workflow_dispatch ]; then
  case ${given[type]} in
    nightly) [ "$(channel_of "${version}")" = nightly ] || fail "packaging/version has ${version}, which is not a nightly" ;;
    release) [ "${version}" = "v${given[version]#v}" ] || fail "packaging/version has ${version}, and not ${given[version]}" ;;
    *) fail "the type is '${given[type]}', and not 'release' or 'nightly'" ;;
  esac
  major=${version#v}
  major=${major%%.*}
  if [ "${given[project]}" != netdata/netdata ]; then
    echo "::notice::Nothing is published from ${given[project]}."
  elif [ -z "${given[registry]}" ]; then
    echo "::notice::Nothing is published, because there is no registry for releases yet."
  elif [ "${major}" -lt 3 ]; then
    # The packages have the name of today's, and would replace them on every system.
    echo "::notice::Nothing is published, because ${version} is older than version 3."
  elif [ "${given[publish]}" != true ]; then
    # The version would be taken, and its archive and its image could never follow.
    echo "::notice::Nothing is published, because from version 3 on only build.yml does that, with the downloads and the images."
  else
    publish=true
  fi
fi
[ "${given[publish]}" != true ] || [ ${publish} = true ] || fail "${version} was to be published, and that is not possible"

# What cannot be taken back must not start with a half of the settings.
if [ ${publish} = true ]; then
  [ -n "${given[storage]}" ] || fail "there is a registry, but nothing says how to write there"
  known=$(sed -n 's/^const SOURCE: &str = "\(.*\)";$/\1/p' src/crates/nd-manager/src/configuration.rs)
  [ "${known}" = "${given[registry]}" ] ||
    fail "nd-manager looks for releases in '${known}', and they would be published in '${given[registry]}'"
  # Against mistakes. Whoever can start this on a branch of their own can change this line there.
  branches=$(git for-each-ref --contains HEAD --format='%(refname:lstrip=3)' refs/remotes/origin)
  grep -qE '^(master|v[0-9]+\.[0-9]+)$' <<< "${branches}" || fail "${commit} is neither on master nor on the branch of a release"
fi

# The last release of any channel on the way to this commit. The commits that changed the version know all of them, and
# the registry knows which of them were published.
previous=
if [ -n "${given[registry]}" ]; then
  REPOSITORY=${given[registry]}
  "${scripts}/trusted-key.sh" "${scratch}/keys"
  start=HEAD
  # This commit is the one that changed the version for this release.
  [ ${publish} = false ] || start=HEAD^
  git rev-parse --verify --quiet "${start}" > /dev/null || fail "the checkout has no history"
  git log --format=%H "${start}" -- packaging/version > "${scratch}/commits"
  while read -r at; do
    candidate=$(git show "${at}:packaging/version" 2> /dev/null) || continue
    is_version "${candidate}" || continue
    # The first releases of this kind.
    [[ ! ${candidate} =~ ^v[012]\. ]] || break
    [ ${publish} = false ] || [ "${candidate}" != "${version}" ] ||
      fail "${version} belongs to an earlier commit. A version cannot be published twice"
    status=0
    get_document "${candidate}" "${scratch}/previous" || status=$?
    [ ${status} -ne "${NOTHING}" ] || continue
    [ ${status} -eq 0 ] || fail "cannot read ${candidate}"
    previous=${candidate}
    break
  done < "${scratch}/commits"
fi
if [ -n "${previous}" ]; then
  [ "${given[first]}" != true ] || fail "${previous} was published before, so this is not the first release"
  check_document "${scratch}/previous" "${previous}" "${scratch}/keys"
  from=$(jq -r '.annotations.commit // ""' "${scratch}/previous/release.json")
  [[ ${from} =~ ^[0-9a-f]{40}$ ]] || fail "${previous} does not say what it was built from"
  git merge-base --is-ancestor "${from}" HEAD || fail "${previous} was built from ${from}, which is not on the way to this commit"
  git show "${from}:packaging/oci/components.json" > "${out}/previous-components.json"
  cp "${scratch}/previous/release.json" "${out}/previous.json"
else
  # If the releases are there and only cannot be found, their users would lose components without a word.
  [ ${publish} = false ] || [ "${given[first]}" = true ] ||
    fail "no release before ${version} was published. If this is the first one, start build.yml or release.yml by hand and say so"
  touch "${out}/first-release"
fi

mode=trial
name=${version}
if [[ ${version} =~ ^v[012]\.[0-9]+\.[0-9]+(-([0-9]+)-nightly)?$ ]]; then
  # The packages replace those of version 2, and refuse to have such a version themselves.
  name=v3.0.0-${BASH_REMATCH[2]:-0}-nightly
  echo "::notice::This trial of ${version} is called ${name}."
fi
level=9
[ ${publish} = false ] || mode=release
[ "${given[event]}" != workflow_dispatch ] || level=19
# The static builds for ARMv6 have no Rust, so there is no nd-manager that could install a release there.
trees=$(python3 .github/scripts/gen-matrix-static.py 0 | jq -c '.include |= map(select(.arch != "armv6l"))')
if [ "${given[event]}" = pull_request ]; then
  trees=$(jq -c '.include |= map(select(.arch == "x86_64"))' <<< "${trees}")
fi

"${scripts}/trusted-key.sh" "${scratch}/trusted"
output mode "${mode}"
output publish "${publish}"
output version "${name}"
output channel "$(channel_of "${version}")"
output commit "${commit}"
output created "${given[created]}"
output level "${level}"
output processors "$(jq -r '[.include[].arch] | join(" ")' <<< "${trees}")"
output trees "$(jq -c . <<< "${trees}")"
output previous "${previous}"
output fingerprint "$(< "${scratch}/trusted/fingerprint")"
