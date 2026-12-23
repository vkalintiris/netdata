#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Checks the archives of all processors and writes the document of the release. The output 'digest' is what the job that
# signs has to compare.
#
# usage: combine.sh TOOL MODE PROCESSORS DIGESTS CREATED PLAN ARCHIVES OUT
#   TOOL        nd-build-release
#   MODE        'release' or 'trial'. Only a trial can lack processors
#   PROCESSORS  those that were built, such as 'x86_64 aarch64'
#   DIGESTS     the outputs of all jobs that built them, as JSON: {"digest-x86_64": "sha256:..."}
#   CREATED     when the pipeline was started, in seconds since 1970
#   PLAN        the directory that plan.sh filled
#   ARCHIVES    has a directory 'archives-ARCH' for each processor
#   OUT         a new file, release.json

set -euo pipefail
. "$(dirname "$0")/lib.sh"

usage="usage: combine.sh TOOL MODE PROCESSORS DIGESTS CREATED PLAN ARCHIVES OUT"
: "${8:?${usage}}"
tool=$1 mode=$2 digests=$4 created=$5 plan=$6 archives=$7 out=$8
read -ra processors <<< "$3"
components=$(dirname "$0")/../../../packaging/oci/components.json

options=()
case ${mode} in
  release) ;;
  trial) options+=(--partial) ;;
  *) fail "the mode is '${mode}', and not 'release' or 'trial'" ;;
esac
[ ${#processors[@]} -gt 0 ] || fail "there are no processors"

directories=()
for processor in "${processors[@]}"; do
  # From the job itself. Whoever can change the archives can also change a file with their digest next to them.
  digest=$(jq -r --arg name "digest-${processor}" '.[$name] // ""' <<< "${digests}")
  is_digest "${digest}" || fail "the job that built for ${processor} has reported no digest"
  options+=(--digest "${digest}")
  directories+=("${archives}/archives-${processor}")
done

if [ -f "${plan}/previous.json" ]; then
  options+=(--previous "${plan}/previous.json" --previous-components "${plan}/previous-components.json")
elif [ -f "${plan}/first-release" ]; then
  options+=(--first-release)
else
  fail "the plan does not say which release came before"
fi

digest=$("${tool}" combine --created "${created}" --components "${components}" "${options[@]}" --out "${out}" "${directories[@]}")
is_digest "${digest}" || fail "nd-build-release printed '${digest}', which is not a digest"
output digest "${digest}"
