#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Fails when a Mach-O is built for a macOS newer than the target: such a program can fail on the oldest supported one.
# The C objects that crates compile need this too: the linked program reports its own version, not theirs.
#
#   check-macos-minos.sh TARGET INSTALL_DIR [BUILD_DIR]
#
# TARGET is CMAKE_OSX_DEPLOYMENT_TARGET of the build. With BUILD_DIR, what cargo's build scripts compiled is checked.
set -euo pipefail

die() { printf >&2 'check-macos-minos: %s\n' "$*"; exit 2; }

[ $# -eq 2 ] || [ $# -eq 3 ] || die "usage: $0 TARGET INSTALL_DIR [BUILD_DIR]"
target=$1
[[ $target =~ ^[0-9]+(\.[0-9]+)*$ ]] || die "not a version: $target"

work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT

# Every file of the list is read, the non Mach-O ones have no version and do not count.
check() {
    local what=$1 list=$2 file versions above checked=0
    while IFS= read -r -d '' file; do
        # -m: a parenthesis in a path is not the "archive(member)" form.
        otool -m -l "$file" > "$work/otool" || die "otool failed on $file"
        versions=$(awk '$1 == "cmd" { old = ($2 == "LC_VERSION_MIN_MACOSX") }
                        $1 == "minos" || (old && $1 == "version") { print $2 }' "$work/otool" | sort -u)
        [ -n "$versions" ] || continue
        checked=$((checked + 1))
        above=$(awk -v target="$target" '
            BEGIN { split(target, t, ".") }
            { split($1, v, ".")
              for (i = 1; i <= 3; i++) if (v[i] + 0 != t[i] + 0) { if (v[i] + 0 > t[i] + 0) print; break } }
            ' <<< "$versions" | tr '\n' ' ')
        if [ -n "$above" ]; then
            printf 'above %s: %s(%s)\n' "$target" "$above" "$file"
            failed=1
        fi
    done < "$list"
    # A wrong directory must not pass.
    [ "$checked" -gt 0 ] || die "no $what found"
    printf 'checked %d %s\n' "$checked" "$what"
}

failed=0

[ -d "$2" ] || die "no such directory: $2"
find "$2" -type f \( -perm -u+x -o -name '*.dylib' -o -name '*.so' -o -name '*.a' -o -name '*.o' \) -print0 > "$work/installed"
check "installed Mach-O files" "$work/installed"

if [ $# -eq 3 ]; then
    [ -d "$3/cargo" ] || die "no cargo directory in: $3"
    find "$3/cargo" -type f -path '*/out/*' \( -name '*.a' -o -name '*.o' \) -print0 > "$work/cargo"
    check "objects of cargo build scripts" "$work/cargo"
fi

exit "$failed"
