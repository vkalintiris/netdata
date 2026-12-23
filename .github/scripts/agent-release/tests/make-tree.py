#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Makes a small release tree with every file that components.json names. The programs do nothing.

usage: make-tree.py PLATFORM OUT [MARK]
  PLATFORM  such as linux/arm/v7
  MARK      goes into every file, to tell builds apart
"""
import json
import os
from pathlib import Path
import struct
import sys

REPO = Path(__file__).resolve().parents[4]
# (class, e_machine) in the header of an ELF file
MACHINES = {'linux/amd64': (2, 62), 'linux/arm64': (2, 183), 'linux/arm/v7': (1, 40), 'linux/arm/v6': (1, 40)}


def program(platform, mark):
    bits, machine = MACHINES[platform]
    ident = b'\x7fELF' + bytes([bits, 1, 1, 0]) + bytes(8)
    if bits == 2:
        header = struct.pack('<HHIQQQIHHHHHH', 2, machine, 1, 0, 0, 0, 0, 64, 0, 0, 0, 0, 0)
    else:
        header = struct.pack('<HHIIIIIHHHHHH', 2, machine, 1, 0, 0, 0, 0, 52, 0, 0, 0, 0, 0)
    return ident + header + mark


def main():
    platform, out = sys.argv[1], Path(sys.argv[2])
    mark = (sys.argv[3] if len(sys.argv) > 3 else '').encode()
    definition = json.loads((REPO / 'packaging/oci/components.json').read_text())
    policy = (REPO / 'src/crates/nd-manager/policy.json').read_text()
    absent = set(definition['platforms'][platform]['absent'])
    programs = {p['path'] for p in json.loads(policy)['programs'].values()}
    for component in definition['components'].values():
        for name in component['files']:
            if name in absent:
                continue
            path = out / (name + 'file' if name.endswith('/') else name)
            path.parent.mkdir(parents=True, exist_ok=True)
            runs = name in programs or name.startswith(('bin/', 'usr/sbin/')) or name.endswith('.plugin')
            path.write_bytes(program(platform, mark) if runs else b'text\n' + mark)
            path.chmod(0o755 if runs else 0o644)
    path = out / 'usr/lib/netdata/nd-manager/policy.json'
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(policy)
    os.chmod(path, 0o644)


main()
