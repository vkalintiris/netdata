#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Where the package repositories take the packages of nd-manager: those of today, for every distribution.

usage: destinations.py
Prints a line for each: DISTRIBUTION ARCH FORMAT PROCESSOR. The first three are for package-upload.sh, and PROCESSOR says
whose packages to send there: one build serves all distributions.
"""
from pathlib import Path
import sys

from ruamel.yaml import YAML

# There are no releases for i386.
PROCESSORS = {'amd64': 'x86_64', 'x86_64': 'x86_64', 'arm64': 'aarch64', 'aarch64': 'aarch64', 'armhf': 'armv7l',
              'armhfp': 'armv7l'}

data = YAML(typ='safe').load(Path(__file__).parents[2] / 'data/distros.yml')
found = {(entry['packages']['repo_distro'], arch, entry['packages']['type'], PROCESSORS[arch])
         for entry in data['include'] if 'packages' in entry
         for arch in entry['packages']['arches'] if arch in PROCESSORS}
if not found:
    sys.exit('distros.yml has no packages')
for destination in sorted(found):
    print(*destination)
