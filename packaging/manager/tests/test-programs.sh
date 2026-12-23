#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Makes a directory for make-packages.sh whose nd-manager is a script. It starts the test binary that run-package.sh mounts,
# because only that accepts the releases of the tests.
#
# usage: test-programs.sh DIR VERSION

set -euo pipefail

usage="usage: test-programs.sh DIR VERSION"
mkdir -p "${1:?${usage}}"
cat > "$1/nd-manager" << END
#!/bin/sh
# With REAL, the version is that of the release.
[ -e /opt/t/version ] || export TEST_VERSION=${2:?${usage}}
exec /nd-manager nd-manager "\$@"
END
chmod 0755 "$1/nd-manager"
