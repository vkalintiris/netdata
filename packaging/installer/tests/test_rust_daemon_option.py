#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""The Rust daemon option, as the installer, the package script and the updater read it."""

import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

INSTALLER = Path(__file__).resolve().parents[1]
COPIES = ('functions.sh', 'install-required-packages.sh', 'netdata-updater.sh')
SHELLS = [shell for shell in ('dash', 'bash', 'ksh', 'zsh') if shutil.which(shell)]


def function(script, name):
    text = (INSTALLER / script).read_text()
    found = re.search(rf'^{name}\(\) \{{\n.*?^\}}\n', text, re.M | re.S)
    if found is None:
        raise AssertionError(f'{script} has no {name}()')
    return found.group(0)


def run(shell, script, *arguments):
    command = [shell, '-c', script, shell, *arguments]
    return subprocess.run(command, capture_output=True, text=True, timeout=30)


class OptionTests(unittest.TestCase):
    def test_the_copies_are_the_same(self):
        for name, scripts in (('cmake_options_want_rust_daemon', COPIES), ('cargo_bin_dir', COPIES[:2])):
            self.assertEqual(len({function(script, name) for script in scripts}), 1, name)

    def test_what_asks_for_the_rust_daemon(self):
        on = ('-DENABLE_RUST_DAEMON=On', '-DENABLE_RUST_DAEMON=2', '-DENABLE_RUST_DAEMON:STRING=yes',
              '-D ENABLE_RUST_DAEMON:BOOL=true', '-DENABLE_RUST_DAEMON="On"', "'-DENABLE_RUST_DAEMON=1'",
              '-DENABLE_RUST_DAEMON=Off -DX=1 -DENABLE_RUST_DAEMON=On')
        off = ('', '-DENABLE_RUST_DAEMON=Off', '-DENABLE_RUST_DAEMON=0', '-DENABLE_RUST_DAEMON=',
               '-DENABLE_RUST_DAEMON=x-NOTFOUND', '-DENABLE_RUST_DAEMONX=On', '-DFOO=On',
               '-DENABLE_RUST_DAEMON=On -D ENABLE_RUST_DAEMON=false')
        script = function(COPIES[0], 'cmake_options_want_rust_daemon') + 'cmake_options_want_rust_daemon "$1"'
        for shell in SHELLS:
            for options in on + off:
                with self.subTest(shell=shell, options=options):
                    self.assertEqual(run(shell, script, options).returncode, 0 if options in on else 1)

    def test_the_saved_options_are_kept_and_the_daemon_asked_for_once(self):
        saved = ('-S ./ -B ./build/ -G Ninja -DNETDATA_USER=netdata -DCMAKE_C_FLAGS="-O2 -g" '
                 '-D ENABLE_RUST_DAEMON:BOOL=true -DENABLE_ML=Off "-DENABLE_RUST_DAEMON=On" ')
        script = function(COPIES[2], 'rust_daemon_cmake_options') + 'rust_daemon_cmake_options "$1"'
        for shell in SHELLS:
            with self.subTest(shell=shell):
                self.assertEqual(run(shell, script, saved).stdout,
                                 '-DCMAKE_C_FLAGS="-O2 -g" -DENABLE_ML=Off -DENABLE_RUST_DAEMON=On\n')

    def test_the_installed_daemon_is_read_and_never_run(self):
        functions = ''.join(function(COPIES[2], name) for name in
                            ('cmake_options_want_rust_daemon', 'rust_daemon_installed', 'daemon_file_is_rust'))
        script = functions + 'NETDATA_PREFIX="$1" NETDATA_CMAKE_OPTIONS="$2"; rust_daemon_installed'
        asked = '-DENABLE_RUST_DAEMON=On'
        with tempfile.TemporaryDirectory() as prefix:
            daemon = Path(prefix) / 'usr/sbin/netdata'
            self.assertEqual(run('sh', script, prefix, asked).returncode, 0)
            daemon.parent.mkdir(parents=True)
            daemon.write_bytes(b'\x00cmake -DX -DENABLE_RUST_DAEMON=On\x00')
            self.assertEqual(run('sh', script, prefix, '').returncode, 0)
            # a C daemon that would hang, with options left over from a Rust installation
            daemon.write_text(f'#!/bin/sh\ntouch {prefix}/ran\nsleep 60\n')
            daemon.chmod(0o755)
            self.assertEqual(run('sh', script, prefix, asked).returncode, 1)
            self.assertFalse((Path(prefix) / 'ran').exists())


if __name__ == '__main__':
    unittest.main()
