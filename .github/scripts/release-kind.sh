#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Says which kind of build the version of this commit needs. From version 3 on, nd-manager installs a signed release on Linux,
# and one run of build.yml makes all of it. Before that, there are native packages and a static build.
#
# usage: release-kind.sh [NAME=VALUE]...
#   event=      the event that started the run
#   project=    the repository on GitHub
#   type=       'release' or 'nightly', of a run that was started by hand or by release.yml
#   registry=   where clients find the releases
#   storage=    how to write there
#
# It reads files of the source in the current directory. Without arguments, nothing is published.
#
# Outputs: major, managed ('true' from version 3 on), and publishes ('true' if it is also a run whose result is for users).

set -euo pipefail

fail() {
  echo "::error::$*" >&2
  exit 1
}

declare -A given=([event]='' [project]='' [type]='' [registry]='' [storage]='')
for argument in "$@"; do
  name=${argument%%=*}
  [[ ${argument} == *=* && -v given[${name}] ]] || fail "usage: release-kind.sh [NAME=VALUE]..."
  given[${name}]=${argument#*=}
done

version=$(< packaging/version)
[[ ${version} =~ ^v?([0-9]+)\.[0-9]+\.[0-9]+([-+].*)?$ ]] || fail "packaging/version has '${version}', which is not a version"
major=$((10#${BASH_REMATCH[1]}))
managed=false
publishes=false
[ "${major}" -lt 3 ] || managed=true

if [ ${managed} = true ] && [ "${given[event]}" = workflow_dispatch ] && [ "${given[project]}" = netdata/netdata ]; then
  # Otherwise the release would be only a trial, and everything around it would be published without it.
  case ${given[type]} in
    nightly | release) ;;
    *) fail "the type is '${given[type]}'. From version 3 on, there are only 'release' and 'nightly'" ;;
  esac
  [ -n "${given[registry]}" ] ||
    fail "${version} cannot be published: the variable AGENT_RELEASES_REGISTRY does not say where. See .github/scripts/agent-release/README.md"
  [ -n "${given[storage]}" ] ||
    fail "${version} cannot be published: the variable AGENT_RELEASES_STORAGE does not say how. See .github/scripts/agent-release/README.md"
  known=$(sed -n 's/^const SOURCE: &str = "\(.*\)";$/\1/p' src/crates/nd-manager/src/configuration.rs)
  [ "${known}" = "${given[registry]}" ] ||
    fail "${version} cannot be published: nd-manager looks for releases in '${known}', and not in '${given[registry]}'"
  publishes=true
fi

echo "${version}: major=${major} managed=${managed} publishes=${publishes}"
if [ -n "${GITHUB_OUTPUT:-}" ]; then
  printf 'major=%s\nmanaged=%s\npublishes=%s\n' "${major}" "${managed}" "${publishes}" >> "${GITHUB_OUTPUT}"
fi
