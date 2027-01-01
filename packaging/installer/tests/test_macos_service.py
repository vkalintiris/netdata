#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""The launchd service, as install-service.sh, the installer and the uninstaller handle it, with a pretended launchd."""

import os
import plistlib
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

INSTALLER = Path(__file__).resolve().parents[1]
ROOT = INSTALLER.parents[1]
SERVICE = 'system/com.github.netdata'
PLIST = '/Library/LaunchDaemons/com.github.netdata.plist'

# The service is loaded while the file `loaded` exists, and it has the process that is written there, if any. After a
# bootout it is there for as many questions more as `ending` says.
LAUNCHCTL = '''#!/bin/sh
echo "$*" >> "$STATE/calls"
case "$1" in
  print)
    [ -f "$STATE/loaded" ] || exit 113
    if [ -f "$STATE/ending" ]; then
      left=$(($(cat "$STATE/ending") - 1))
      if [ "$left" -le 0 ]; then rm "$STATE/loaded" "$STATE/ending"; else echo "$left" > "$STATE/ending"; fi
    fi
    printf 'system/com.github.netdata = {\\n'
    pid=$(cat "$STATE/loaded" 2>/dev/null)
    [ -z "$pid" ] || printf '\\tpid = %s\\n' "$pid"
    printf '}\\n'
    ;;
  bootout) echo 3 > "$STATE/ending"; exit 36 ;;
  bootstrap) [ ! -f "$STATE/loaded" ] || exit 5; echo 42 > "$STATE/loaded" ;;
esac
'''


class ServiceTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix='netdata-launchd-')
        self.addCleanup(temp.cleanup)
        self.state = Path(temp.name)
        tools = self.state / 'bin'
        tools.mkdir()
        for name, text in (('launchctl', LAUNCHCTL), ('uname', '#!/bin/sh\necho Darwin\n'),
                           ('sleep', '#!/bin/sh\n'), ('install', '#!/bin/sh\necho "install $*" >> "$STATE/calls"\n')):
            (tools / name).write_text(text)
            (tools / name).chmod(0o755)
        self.env = dict(os.environ, STATE=str(self.state), PATH=f'{tools}:{os.environ["PATH"]}')

    def loaded(self, process=''):
        (self.state / 'loaded').write_text(process)

    def calls(self, *without):
        path = self.state / 'calls'
        lines = path.read_text().splitlines() if path.exists() else []
        return [line.split()[0] for line in lines if line.split()[0] not in without]

    def install(self, *options):
        result = subprocess.run(
            ['sh', str(ROOT / 'system/install-service.sh.in'), '--source', str(ROOT / 'system'), '--cmds', *options],
            env=self.env, capture_output=True, text=True, timeout=60)
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout

    def test_a_new_service_is_loaded(self):
        commands = self.install()
        self.assertEqual(self.calls('print'), ['install', 'bootstrap'])
        self.assertIn(f"NETDATA_START_CMD='launchctl kickstart {SERVICE}'", commands)
        self.assertIn(f"NETDATA_STOP_CMD='launchctl kill SIGTERM {SERVICE}'", commands)

    def test_the_old_agent_has_ended_before_the_new_one_is_loaded(self):
        self.loaded('7')
        self.install()
        self.assertEqual(self.calls('print'), ['install', 'bootout', 'bootstrap'])
        self.assertEqual((self.state / 'loaded').read_text(), '42\n')

    def test_without_a_start_a_running_agent_is_left_alone(self):
        self.loaded('7')
        self.install('--dont-start')
        self.assertEqual(self.calls('print'), ['install'])

    def test_without_a_start_a_stopped_agent_stays_stopped(self):
        for loaded in (False, True):
            with self.subTest(loaded=loaded):
                if loaded:
                    self.loaded()
                commands = self.install('--dont-start')
                self.assertNotIn('bootstrap', self.calls())
                self.assertFalse((self.state / 'loaded').exists())
                self.assertIn(f"NETDATA_START_CMD='launchctl bootstrap system {PLIST}'", commands)

    def test_the_uninstaller_waits_for_the_end_of_the_agent(self):
        self.loaded('7')
        text = (INSTALLER / 'netdata-uninstaller.sh').read_text()
        functions = ''.join(re.search(rf'^{name}\(\) \{{\n.*?^\}}\n', text, re.M | re.S).group(0)
                            for name in ('launchd_service_loaded', 'unload_launchd_service'))
        subprocess.run(['sh', '-c', functions + 'unload_launchd_service && ! launchd_service_loaded'],
                       env=self.env, check=True, timeout=60)

    def test_only_the_agent_of_the_prefix_is_signalled(self):
        for script in ('functions.sh', 'netdata-uninstaller.sh'):
            function = re.search(r'^pidisnetdata\(\) \{\n.*?^\}\n', (INSTALLER / script).read_text(), re.M | re.S).group(0)
            # /proc decides where it exists
            function = function.replace('[ -d /proc/self ]', 'false')
            check = function + 'ps() { echo "$COMMAND"; }; NETDATA_PREFIX=/usr/local/netdata; pidisnetdata "$1"'
            for command, pid, own in (('/usr/local/netdata/usr/sbin/netdata', '7', True), ('/usr/local/netdata/usr/sbin/netdata', '', False),
                                      ('/opt/homebrew/bin/netdata', '7', False), ('', '7', False)):
                with self.subTest(script=script, command=command, pid=pid):
                    result = subprocess.run(['sh', '-c', check, 'sh', pid], env=dict(self.env, COMMAND=command), timeout=30)
                    self.assertEqual(result.returncode == 0, own)

    def test_launchd_waits_as_long_as_systemd(self):
        plist = plistlib.loads((ROOT / 'system/launchd/netdata.plist.in').read_bytes())
        unit = (ROOT / 'system/systemd/netdata.service.in').read_text()
        self.assertEqual(plist['ExitTimeOut'], int(re.search(r'^TimeoutStopSec=(\d+)$', unit, re.M).group(1)))
        self.assertEqual(plist['KeepAlive'], {'SuccessfulExit': False})


if __name__ == '__main__':
    unittest.main()
