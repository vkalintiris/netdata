# SPDX-License-Identifier: GPL-3.0-or-later
"""Functions of kickstart for systems with nd-manager. Nothing here installs or removes anything."""
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import tempfile
import unittest

SOURCE = (Path(__file__).resolve().parents[1] / 'kickstart.sh').read_text()


def functions(*names):
    found = (re.search(rf'^{name}\(\) \{{\n.*?^}}', SOURCE, re.M | re.S).group() for name in names)
    return '\n'.join(found) + '\n'


class Case(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)

    def sh(self, script):
        stubs = '''
progress() { echo "$*"; }
warning() { echo "warning: $*"; }
fatal() { echo "fatal: $2"; exit 1; }
run_as_root() { "$@"; }
DRY_RUN=0
'''
        environment = {'PATH': os.environ['PATH'], 'TMPDIR': str(self.root)}
        return subprocess.run(['sh', '-c', stubs + script], cwd=self.root, env=environment, capture_output=True, text=True)

    def executable(self, name, text):
        path = self.root / name
        path.write_text('#!/bin/sh\n' + text)
        path.chmod(0o755)
        return shlex.quote(str(path))


class WaitTest(Case):
    WORKS = {'service': {'pid': 1, 'answers': None}, 'operation': {'running': True}, 'migration': None}
    STARTS = {'service': {'pid': 1, 'answers': False}, 'operation': {'running': False}, 'migration': None}
    ANSWERS = {'service': {'pid': 1, 'answers': True}, 'operation': {'running': False}, 'migration': None}
    STOPPED = {'service': None, 'operation': {'running': False}, 'migration': None}
    MIGRATES = {'service': None, 'operation': {'running': False}, 'migration': {'step': 'copies the state'}}

    def wait(self, *states):
        """With one of the states for each time that kickstart looks. The last one stays."""
        for number, state in enumerate(states):
            (self.root / f'{number}.json').write_text(json.dumps(state, indent=2))
        count = shlex.quote(str(self.root / 'count'))
        manager = self.executable('nd-manager', f'''
n=$(cat {count} 2> /dev/null || echo 0)
[ "$n" -ge {len(states) - 1} ] || echo "$((n + 1))" > {count}
cat "$(dirname {count})/$n.json"
''')
        script = functions('read_manager_state', 'wait_for_manager') + f'''
ND_MANAGER={manager}; ND_MANAGER_WAIT=100; ND_MANAGER_DOWNLOAD_WAIT=200
has_service_manager() {{ :; }}; sleep() {{ :; }}
wait_for_manager; status=$?
echo "$status after $waited"
'''
        return self.sh(script).stdout.splitlines()

    def test_the_agent_answers(self):
        self.assertEqual('0 after 4', self.wait(self.WORKS, self.STARTS, self.ANSWERS)[-1])

    def test_no_service(self):
        self.assertEqual('1 after 58', self.wait(self.STOPPED)[-1])

    def test_a_service_that_starts_again_is_not_stopped(self):
        self.assertEqual('0 after 4', self.wait(self.STOPPED, self.STARTS, self.ANSWERS)[-1])

    def test_an_agent_that_never_answers(self):
        self.assertEqual('2 after 100', self.wait(self.STARTS)[-1])

    def test_a_download_gets_more_time(self):
        self.assertEqual('2 after 200', self.wait(self.WORKS)[-1])

    def test_a_migration_is_no_stopped_service(self):
        lines = self.wait(self.MIGRATES)
        self.assertEqual('2 after 100', lines[-1])
        self.assertIn('copies the state', lines[0])


class UninstallTest(Case):
    def uninstall(self, prefix, status=0, dry_run=0, old_prefix=''):
        # Without an uninstaller in the prefix, kickstart gets the one of the network.
        script = functions('uninstall') + f'''
set_tmpdir() {{ tmpdir={shlex.quote(str(self.root))}; }}
get_system_info() {{ :; }}
detect_existing_install() {{ ndprefix={shlex.quote(prefix)}; }}
download() {{ : > "$2"; }}
run_script() {{ echo "ran $2 $3"; return {status}; }}
INTERACTIVE=0; DRY_RUN={dry_run}; OLD_INSTALL_PREFIX={shlex.quote(old_prefix)}
uninstall
'''
        return self.sh(script)

    def test_nothing_is_installed(self):
        result = self.uninstall('')
        self.assertEqual(0, result.returncode)
        self.assertIn('nothing to uninstall', result.stdout)
        self.assertNotIn('ran', result.stdout)

    def test_a_prefix_that_somebody_names(self):
        self.assertIn('ran --yes --force', self.uninstall('', old_prefix=str(self.root / 'none')).stdout)

    def test_the_status_of_the_uninstaller_counts(self):
        prefix = str(self.root / 'prefix')
        self.assertEqual(0, self.uninstall(prefix).returncode)
        self.assertEqual(1, self.uninstall(prefix, status=3).returncode)

    def test_a_dry_run(self):
        result = self.uninstall(str(self.root / 'prefix'), dry_run=1)
        self.assertEqual(0, result.returncode)
        self.assertNotIn('ran', result.stdout)

    def test_cleaning_up_does_not_end_a_dry_run(self):
        victim = self.root / 'temporary'
        victim.mkdir()
        script = functions('cleanup', 'run_as_root_silent', 'handle_existing_install') + f'''
drop_unused_manager_settings() {{ :; }}; confirm_root_support() {{ ROOTCMD=env; }}
detect_existing_install() {{ echo looked; exit; }}
NO_CLEANUP=; DRY_RUN=1; tmpdir={shlex.quote(str(victim))}
cleanup
WAS_UNINSTALLED=1
handle_existing_install
echo "DRY_RUN=$DRY_RUN"
'''
        self.assertEqual('DRY_RUN=1\n', self.sh(script).stdout)
        self.assertFalse(victim.exists())


class ArchiveTest(Case):
    def install(self, listed, status):
        archive = self.executable('archive', f'[ "$1" != --list ] || {{ echo {listed}; exit; }}\nexit {status}\n')
        # Never the real directory.
        source = functions('try_static_install', 'brings_manager').replace('/opt/netdata', str(self.root / 'opt'))
        script = source + f'''
set_static_archive_urls() {{ :; }}; check_for_remote_file() {{ :; }}; verify_manifest() {{ :; }}
write_manager_settings() {{ :; }}; has_manager() {{ return 1; }}; offline_release() {{ :; }}
download() {{ cp {archive} "$2"; }}; run() {{ "$@"; }}
NETDATA_MANIFEST_INSTALL=0; INTERACTIVE=0; SYSARCH=x86_64; NETDATA_STATIC_ARCHIVE_NAME=fixture.run
NETDATA_OFFLINE_INSTALL_SOURCE=; NETDATA_INSTALLER_OPTIONS=; tmpdir={shlex.quote(str(self.root))}
try_static_install
echo "status $?"
'''
        return self.sh(script).stdout.splitlines()[-1]

    def test_no_build_on_top_of_nd_manager(self):
        self.assertEqual('fatal: F0539', self.install('./usr/sbin/nd-manager', 3))
        self.assertEqual('fatal: F053E', self.install('./usr/sbin/nd-manager', 1))

    def test_an_earlier_version_can_be_built(self):
        self.assertEqual('status 2', self.install('./netdata-installer.sh', 1))


class ProcessorTest(Case):
    def directory(self, arch, version, extra=''):
        script = functions('find_newest_major', 'set_static_archive_urls') + f'''
set_tmpdir() {{ tmpdir={shlex.quote(str(self.root))}; }}; check_for_remote_file() {{ :; }}
download() {{ [ "$1" = https://host/nightly/latest/Version ] && [ -n "{version}" ] && echo "{version}" > "$2"; }}
RELEASE_ARTIFACT_URL_PREFIX=https://host; SYSARCH={arch}
{extra}
set_static_archive_urls nightly
echo "$NETDATA_STATIC_ARCHIVE_URL_PREFIX"
'''
        return self.sh(script).stdout.splitlines()[-1]

    def test_armv6l_stays_with_version_2(self):
        self.assertEqual('https://host/stable/2', self.directory('armv6l', 'v3.0.0-7-nightly'))
        self.assertEqual('https://host/nightly/latest', self.directory('armv6l', 'v2.14.0-7-nightly'))
        self.assertEqual('https://host/nightly/latest', self.directory('armv6l', ''))
        self.assertEqual('https://host/nightly/latest', self.directory('armv7l', 'v3.0.0-7-nightly'))

    def test_what_somebody_asks_for_counts(self):
        self.assertEqual('https://host/nightly/v3.1.0', self.directory('armv6l', 'v3.1.0', 'INSTALL_VERSION=3.1.0'))
        self.assertEqual('https://mirror', self.directory('armv6l', 'v3.1.0', 'NETDATA_ARTIFACT_URL_PREFIX=https://mirror'))


if __name__ == '__main__':
    unittest.main()
