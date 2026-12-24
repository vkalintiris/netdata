#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Installations from source that run the Agent through nd-manager."""
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[3]
FUNCTIONS = ROOT / 'packaging/installer/functions.sh'
INSTALLER = (ROOT / 'netdata-installer.sh').read_text()
MODULES = ROOT / 'packaging/cmake/Modules'

# The functions decide with these about the system. chown needs root, and is only written down.
SYSTEM = '''
uname() { echo "${TEST_SYSTEM:-Linux}"; }
id() { echo "${TEST_UID:-0}"; }
warning() { echo "warning: $*"; }
fatal() { echo "fatal $2: $1"; exit 1; }
progress() { :; }
run() { case "$*" in *chown*) echo "$*" ;; *) "$@" ;; esac; }
'''


class Shell(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix='netdata-source-manager-')
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.source = self.root / 'source'
        (self.source / 'packaging').mkdir(parents=True)
        (self.source / 'src/crates').mkdir(parents=True)
        self.version('v3.0.0')
        (self.source / 'src/crates/Cargo.toml').write_text('[workspace.package]\nrust-version = "1.91"\n')

    def version(self, version):
        (self.source / 'packaging/version').write_text(version + '\n')

    def shell(self, script, shell='sh', **env):
        env = dict(os.environ, NETDATA_SOURCE_DIR=str(self.source), HOME=str(self.root / 'home'), **env)
        return subprocess.run([shell, '-c', f'. "{FUNCTIONS}"\n{SYSTEM}\n{script}'],
                              capture_output=True, text=True, env=env)


class DecisionTests(Shell):
    def decides(self, version='v3.0.0', **env):
        self.version(version)
        return self.shell('runs_through_manager', **env).returncode == 0

    def test_only_root_on_linux_from_version_3_on(self):
        for version, expected in (('v3.0.0', True), ('v3.0.0-1-nightly', True), ('v10.1.0', True), ('3.1.0', True),
                                  ('v2.99.9-400-nightly', False), ('v2.13.0-724-nightly', False), ('', False)):
            with self.subTest(version=version):
                self.assertEqual(self.decides(version), expected)
        for env in (dict(TEST_SYSTEM='Darwin'), dict(TEST_SYSTEM='FreeBSD'), dict(TEST_UID='1000'),
                    dict(STAGE_DIR='/stage'), dict(IS_NETDATA_STATIC_BINARY='yes')):
            with self.subTest(env=env):
                self.assertFalse(self.decides(**env))
        self.assertTrue(self.decides(IS_NETDATA_STATIC_BINARY='no'))

    def test_the_build_gets_the_option_only_then(self):
        script = 'check_for_module() { return 1; }\nprepare_cmake_options\necho "${NETDATA_CMAKE_OPTIONS}"'
        for version, expected in (('v3.0.0', ['On']), ('v2.13.0', [])):
            self.version(version)
            result = self.shell(script, NETDATA_BUILD_DIR='build')
            self.assertEqual(re.findall(r'-DENABLE_ND_MANAGER=(\w+)', result.stdout), expected, result.stderr)


class PreconditionTests(Shell):
    def check(self, before='', **env):
        env.setdefault('NETDATA_PREFIX', '')
        # The parts that look at this system.
        script = before + '\ncheck_for_manager\necho "FREEIPMI=${ENABLE_FREEIPMI}"'
        return self.shell(script, **env).stdout

    def rust(self, version, with_rustc=True):
        directory = self.root / 'home/.cargo/bin'
        shutil.rmtree(directory, ignore_errors=True)
        directory.mkdir(parents=True)
        for name in ('cargo', 'rustc')[:2 if with_rustc else 1]:
            (directory / name).write_text(f'#!/bin/sh\necho "{name} {version} (abc 2026-01-01)"\n')
            (directory / name).chmod(0o755)

    def test_rust_must_be_there_and_new_enough(self):
        safe = 'others_can_change() { return 1; }'
        for version, with_rustc, expected in (('1.90.9', True, 'only 1.90.9'), ('1.91.0', False, 'no usable cargo'),
                                              ('1.91.0', True, None), ('2.0.0', True, None)):
            with self.subTest(version=version, with_rustc=with_rustc):
                self.rust(version, with_rustc)
                output = self.check(safe)
                if expected:
                    self.assertIn('fatal I0020: Netdata version 3 and later need Rust 1.91', output)
                    self.assertIn(expected, output)
                    self.assertIn('rustup', output)
                else:
                    self.assertEqual(output, 'FREEIPMI=0\n')

    def test_freeipmi_is_replaced(self):
        self.rust('1.95.0')
        output = self.check('others_can_change() { return 1; }', ENABLE_FREEIPMI='1')
        self.assertIn('warning: --enable-plugin-freeipmi has no effect', output)
        self.assertTrue(output.endswith('FREEIPMI=0\n'))

    def test_the_directory_must_belong_to_root(self):
        self.rust('1.95.0')
        output = self.check(NETDATA_PREFIX=str(self.root / 'mine/netdata'))
        self.assertIn(f"fatal I0021: Users other than root can change the directory '{self.root}'", output)

    def test_what_others_can_change(self):
        # The modes and owners come from here, because only root could make such directories.
        modes = {'/': '0 755', str(self.root): '0 755', str(self.root / 'a'): '0 755'}
        (self.root / 'a/b').mkdir(parents=True)
        (self.root / 'link').symlink_to('a')
        parent = self.root.parent
        while str(parent) != '/':
            modes[str(parent)] = '0 1777'
            parent = parent.parent
        for changed, path, expected in ((None, 'a/b', None), (None, 'a/new/x/y', None), (None, 'link/b', None),
                                        ('1000 755', 'a/b', 'a'), ('0 775', 'link/b', 'a'), ('0 757', 'a/new/x', 'a'),
                                        ('0 1777', 'a/b', None), ('0 2755', 'a/b', None), ('0 2775', 'a/b', 'a')):
            with self.subTest(changed=changed, path=path):
                known = dict(modes)
                if changed:
                    known[str(self.root / 'a')] = changed
                cases = ''.join(f'"{name}") echo "{mode}" ;; ' for name, mode in known.items())
                result = self.shell(f'stat() {{ case "$3" in {cases} *) return 1 ;; esac; }}\n'
                                    f'others_can_change "{self.root}/{path}" && echo "${{changeable}}"')
                self.assertEqual(result.stdout.strip(), str(self.root / expected) if expected else '', result.stderr)


class PermissionTests(Shell):
    def install(self, prefix):
        files = {
            'usr/libexec/netdata/nd-manager': 0o775, 'usr/libexec/netdata/install-service.sh': 0o644,
            'usr/libexec/netdata/plugins.d/apps.plugin': 0o4750, 'usr/libexec/netdata/plugins.d/ndsudo': 0o4750,
            'usr/libexec/netdata/plugins.d/netflow-plugin': 0o755, 'usr/libexec/netdata/plugins.d/data': 0o6775,
            'usr/libexec/netdata/plugins.d/freeipmi.plugin': 0o4750,
            'usr/lib/netdata/nd-manager/policy.json': 0o664, 'etc/netdata/netdata.conf': 0o664,
        }
        for name, mode in files.items():
            path = prefix / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.touch()
            path.chmod(mode)
        for path in [prefix, *prefix.rglob('*')]:
            if path.is_dir():
                path.chmod(0o775)
        result = self.shell('set_manager_permissions', NETDATA_PREFIX=str(prefix), NETDATA_GROUP='nd')
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout

    def mode(self, path):
        return oct(path.stat().st_mode & 0o7777)

    def test_no_file_has_privileges(self):
        prefix = self.root / 'opt/netdata'
        output = self.install(prefix)
        for name, expected in {
                'usr/libexec/netdata/nd-manager': 0o755, 'usr/libexec/netdata/install-service.sh': 0o755,
                'usr/libexec/netdata/plugins.d/apps.plugin': 0o750, 'usr/libexec/netdata/plugins.d/ndsudo': 0o750,
                'usr/libexec/netdata/plugins.d/netflow-plugin': 0o750, 'usr/libexec/netdata/plugins.d/data': 0o644,
                'usr/lib/netdata/nd-manager/policy.json': 0o644, 'usr/lib/netdata/nd-manager': 0o755,
                '': 0o755, 'usr': 0o755, 'usr/lib': 0o755, 'usr/libexec': 0o755, 'etc': 0o755,
                # Not for this program to decide.
                'etc/netdata': 0o775, 'etc/netdata/netdata.conf': 0o664}.items():
            with self.subTest(name=name):
                self.assertEqual(self.mode(prefix / name), oct(expected))
        self.assertFalse((prefix / 'usr/libexec/netdata/plugins.d/freeipmi.plugin').exists())
        self.assertIn(f'chown -R -h root:root {prefix}/usr/libexec/netdata {prefix}/usr/lib/netdata\n', output)
        self.assertIn(f'chown root:nd {prefix}/usr/libexec/netdata/plugins.d/ndsudo\n', output)
        self.assertNotIn('warning', output)

    def test_directories_of_the_system_stay_as_they_are(self):
        prefix = self.root / 'usr/local'
        output = self.install(prefix)
        self.assertEqual([self.mode(prefix / name) for name in ('', 'usr', 'usr/lib')], [oct(0o775)] * 3)
        self.assertNotIn(f'root:root {prefix}\n', output)


class ServiceTests(Shell):
    def commands(self, script, **env):
        """What is run to stop or start, with the processes that are left after each command."""
        prelude = '''
manager_pids() { cat "$TEST_STATE/manager" 2> /dev/null; }
netdata_pids() { cat "$TEST_STATE/agent" 2> /dev/null; }
stop_netdata_on_pid() { echo "kill $1"; rm -f "$TEST_STATE/agent" "$TEST_STATE/manager"; }
sleep() { :; }
run_install_service_script() { [ -z "$TEST_SERVICE" ] || { NETDATA_STOP_CMD="$TEST_SERVICE stop"; }; }
run() { echo "$*"; [ -z "$TEST_WORKS" ] || rm -f "$TEST_STATE/agent" "$TEST_STATE/manager"; }
'''
        state = self.root / 'state'
        shutil.rmtree(state, ignore_errors=True)
        state.mkdir()
        for name in env.pop('running', '').split():
            (state / name).write_text('42\n')
        env = dict(dict(TEST_SERVICE='', TEST_WORKS='1', NETDATA_PREFIX='/opt/netdata'), **env)
        return self.shell(prelude + script, TEST_STATE=str(state), **env)

    def test_the_earlier_agent_is_stopped(self):
        script = '/opt/netdata/usr/lib/netdata/system/initd/init.d/netdata stop\n'
        for env, expected in ((dict(running=''), ''),
                              (dict(running='agent', TEST_SERVICE='systemctl'), 'systemctl stop\n'),
                              (dict(running='manager agent'), script),
                              (dict(running='agent', TEST_WORKS=''), 'kill 42\n')):
            with self.subTest(env=env):
                result = self.commands('stop_before_manager', **env)
                self.assertEqual((result.returncode, result.stdout), (0, expected), result.stderr)
        # Nothing may start next to it.
        result = self.commands('stop_before_manager', running='manager', TEST_SERVICE='sv', TEST_WORKS='')
        self.assertEqual((result.returncode, result.stdout),
                         (1, 'sv stop\n' + script + 'warning: Cannot stop the running netdata.\n'), result.stderr)

    def test_the_agent_never_starts_without_nd_manager(self):
        for running, expected in (('', 1), ('agent', 1), ('manager', 1), ('manager agent', 0)):
            with self.subTest(running=running):
                result = self.commands('start_through_manager', running=running, TEST_WORKS='',
                                       NETDATA_START_CMD='service start')
                self.assertEqual((result.returncode, result.stdout), (expected, 'service start\n'), result.stderr)

    def test_the_installer_keeps_the_order(self):
        order = ['  check_for_manager\n', 'if ! run ${cmake} --build', '  set_manager_permissions ||',
                 '    stop_before_manager ||', 'install_netdata_service ||', '    start_through_manager ||']
        places = [INSTALLER.index(text) for text in order]
        self.assertEqual(places, sorted(places))


@unittest.skipUnless(shutil.which('cmake'), 'CMake is required')
class ServiceFileTests(Shell):
    SYSTEM_FILES = 'usr/lib/netdata/system'

    def build(self, prefix, change=None, xenstat='OFF'):
        for name in ('packaging/manager/archive', 'system'):
            shutil.copytree(ROOT / name, self.source / name, dirs_exist_ok=True)
        policy = Path('src/crates/nd-manager/policy.json')
        (self.source / policy).parent.mkdir(exist_ok=True)
        shutil.copy(ROOT / policy, self.source / policy)
        if change:
            change()
        directories = ''.join(f'set({name}_POST "{prefix}/{path}/netdata")\n' for name, path in (
            ('configdir', 'etc'), ('cachedir', 'var/cache'), ('varlibdir', 'var/lib'), ('logdir', 'var/log')))
        (self.source / 'CMakeLists.txt').write_text(f'''cmake_minimum_required(VERSION 3.16)
project(services NONE)
set(ENABLE_ND_MANAGER ON)
set(ENABLE_PLUGIN_XENSTAT {xenstat})
set(NETDATA_USER nd)
set(NETDATA_RUNTIME_PREFIX "{prefix}")
set(LIBEXEC_DEST usr/libexec/netdata)
set(LIBDIR_DEST usr/lib/netdata)
set(SYSTEM_DEST ${{LIBDIR_DEST}}/system)
{directories}
function(corrosion_install)
endfunction()
include({MODULES}/NetdataManager.cmake)
netdata_install_manager_services()
''')
        build, stage = self.root / 'build', self.root / 'stage'
        shutil.rmtree(build, ignore_errors=True)
        shutil.rmtree(stage, ignore_errors=True)
        result = subprocess.run(['cmake', '-S', str(self.source), '-B', str(build), '-DCMAKE_INSTALL_PREFIX=/'],
                                capture_output=True, text=True)
        if result.returncode == 0:
            subprocess.run(['cmake', '--install', str(build)], check=True, capture_output=True,
                           env=dict(os.environ, DESTDIR=str(stage)))
        return result, stage

    def test_every_service_starts_this_nd_manager(self):
        for prefix in ('', '/opt/netdata'):
            result, stage = self.build(prefix)
            self.assertEqual(result.returncode, 0, result.stderr)
            files = stage / self.SYSTEM_FILES
            program = f'{prefix}/usr/libexec/netdata/nd-manager'
            command = f'{program} --release {prefix or "/"} --user nd -P /run/netdata/netdata.pid -D'
            for name, lines in {
                    'systemd/netdata.service': [f'ExecStartPre=-+{program} settle', f'ExecStart={command}',
                                                f'Environment=NETDATA_LIB_DIR={prefix}/var/lib/netdata'],
                    'systemd/netdata.service.v235': [f'ExecStart={command}'],
                    'runit/run': [f'exec {command} >> "${{log}}" 2>&1'],
                    'dinit/netdata': [f'command = {command}'],
                    'openrc/init.d/netdata': [
                        f'command={program}', f'command_args="--release {prefix or "/"} --user nd '
                        '${NETDATA_EXTRA_ARGS} -P /run/netdata/netdata.pid -D"'],
                    'lsb/init.d/netdata': [
                        f'program={program}', f'    "${{program}}" --release {prefix or "/"} --user nd ${{EXTRA_OPTS}} '
                        '-P "${agent_pidfile}" -D < /dev/null >> "${log}" 2>&1 &']}.items():
                with self.subTest(prefix=prefix, name=name):
                    text = (files / name).read_text()
                    for line in lines:
                        self.assertIn(line, text.splitlines())
                    self.assertNotIn('/usr/sbin/nd-manager', text)
                    self.assertNotIn('/opt/netdata/var/run', text)
                    self.assertNotRegex(text, '@[a-z_]+_POST@')
            self.assertTrue(os.access(files / 'initd/init.d/netdata', os.X_OK))
            self.assertEqual((files / 'initd/init.d/netdata').read_text(), (files / 'lsb/init.d/netdata').read_text())
            self.assertTrue((stage / 'usr/lib/netdata/nd-manager/policy.json').is_file())

    def test_the_unit_allows_what_xenstat_needs(self):
        units = []
        for xenstat in ('OFF', 'ON'):
            result, stage = self.build('', xenstat=xenstat)
            self.assertEqual(result.returncode, 0, result.stderr)
            units.append((stage / self.SYSTEM_FILES / 'systemd/netdata.service').read_text())
        self.assertNotIn('IPC_LOCK', units[0])
        more = '# is required for xenstat.plugin\nCapabilityBoundingSet=CAP_IPC_LOCK\n'
        self.assertIn('\n' + more, units[1])
        self.assertEqual(units[1].replace(more, ''), units[0])

    def test_a_changed_archive_is_noticed(self):
        for name in ('openrc', 'init.d', 'runit', 'dinit'):
            def change():
                path = self.source / 'packaging/manager/archive' / name
                path.write_text(path.read_text().replace('/usr/sbin/nd-manager', '/usr/bin/nd-manager'))
            with self.subTest(name=name):
                result, _ = self.build('', change)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(f'packaging/manager/archive/{name} has no', result.stderr)


class PackageUnitTests(unittest.TestCase):
    def test_the_unit_of_packages_is_the_same(self):
        values = dict(re.findall(r'^set\((\w+_POST) (.+)\)$',
                                 (ROOT / 'packaging/manager/CMakeLists.txt').read_text(), re.M))
        unit = (ROOT / 'system/systemd/netdata.service.nd-manager.in').read_text()
        unit = re.sub('@([A-Za-z_]+)@', lambda name: values[name[1]], unit)
        self.assertIn('\nExecStartPre=-+/usr/sbin/nd-manager settle\n', unit)
        self.assertIn('\nExecStart=/usr/sbin/nd-manager run -P /run/netdata/netdata.pid -D\n', unit)


if __name__ == '__main__':
    unittest.main()
