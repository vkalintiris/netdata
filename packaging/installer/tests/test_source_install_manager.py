#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Installations from source that run the Agent through nd-manager."""
import os
from pathlib import Path
import platform
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[3]
FUNCTIONS = ROOT / 'packaging/installer/functions.sh'
INSTALLER = (ROOT / 'netdata-installer.sh').read_text()
SERVICE_SCRIPT = ROOT / 'system/install-service.sh.in'
MODULES = ROOT / 'packaging/cmake/Modules'
# From version 3 on, by ipmi.plugin and go.d.plugin.
REPLACED = ('cups.plugin', 'freeipmi.plugin', 'systemd-units.plugin')
# The system call that ends only one thread.
EXIT = {'x86_64': 60, 'aarch64': 93}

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

    def shell(self, script, shell='sh', functions=FUNCTIONS, **env):
        env = dict(os.environ, NETDATA_SOURCE_DIR=str(self.source), HOME=str(self.root / 'home'), **env)
        return subprocess.run([shell, '-c', f'. "{functions}"\n{SYSTEM}\n{script}'],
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

    def test_rust_of_root_is_found_without_a_home(self):
        # systemd sets none for the updater. The directory is an argument, because /root cannot be written here.
        self.rust('1.95.0')
        text = FUNCTIONS.read_text()
        self.assertIn('"${HOME:-/root}/.cargo/bin:', text)
        changed = self.root / 'functions.sh'
        changed.write_text(text.replace('${HOME:-/root}', '${HOME:-' + str(self.root / 'home') + '}'))
        result = subprocess.run(['sh', '-c', f'. "{changed}"\nunset HOME\nrust_covers_required_version && echo "$cargo_cmd"'],
                                capture_output=True, text=True,
                                env=dict(NETDATA_SOURCE_DIR=str(self.source), PATH='/usr/bin:/bin'))
        self.assertEqual(result.stdout, f'{self.root}/home/.cargo/bin/cargo\n', result.stderr)

    def test_freeipmi_is_replaced(self):
        self.rust('1.95.0')
        output = self.check('others_can_change() { return 1; }', ENABLE_FREEIPMI='1')
        self.assertIn('warning: --enable-plugin-freeipmi has no effect', output)
        self.assertTrue(output.endswith('FREEIPMI=0\n'))

    def test_the_directory_must_belong_to_root(self):
        self.rust('1.95.0')
        prefix = self.root / 'mine/netdata'
        output = self.check(NETDATA_PREFIX=str(prefix))
        self.assertIn(f"fatal I0021: Users other than root can change '{self.root}'", output)
        self.assertIn(f"programs of Netdata in '{prefix}/usr/sbin'", output)

    def test_no_answer_is_not_a_yes(self):
        self.rust('1.95.0')
        for broken in ('ls() { return 1; }', 'ls() { echo "ls: unknown option"; }'):
            with self.subTest(broken=broken):
                output = self.check(broken)
                self.assertIn("fatal I0021: Cannot find out whether users other than root can change '/'", output)
                self.assertNotIn('Users other than root can change', output)

    # The table with real owners and modes, which also asks nd-manager, needs root:
    # src/crates/nd-manager/tests/privileged/paths.rs
    def look(self, changed, script, **env):
        """Runs the script with owners and modes from here: all belongs to root, except what 'changed' says."""
        known = {f'{self.root}/{name}' if name else str(self.root): entry for name, entry in changed.items()}
        cases = ''.join(f'"{name}") echo "{entry}" ;; ' for name, entry in known.items())
        return self.shell(f'''programs_of_others() {{ :; }}
ls() {{
  case "$2" in {cases} *) if [ -L "$2" ]; then echo "lrwxrwxrwx 1 0 0"; else echo "drwxr-xr-x 1 0 0"; fi ;; esac
}}
{script}''', **env)

    def test_what_others_can_change(self):
        for name in ('a/b', 'theirs', 'usr/local'):
            (self.root / name).mkdir(parents=True)
        (self.root / 'link').symlink_to('a')
        (self.root / 'theirs/link').symlink_to(self.root / 'a')
        (self.root / 'up').symlink_to('theirs/../a')
        (self.root / 'loop').symlink_to('loop')
        for changed, path, expected in (
                ({}, 'a/b', None), ({}, 'a/new/x/y', None), ({}, 'link/b', None), ({}, 'loop', 'loop?'),
                ({'a': 'drwxr-xr-x 1 1000 0'}, 'a/b', 'a'), ({'a': 'drwxrwxr-x 1 0 0'}, 'link/b', 'a'),
                ({'a': 'drwxr-xrwx 1 0 0'}, 'a/new/x', 'a'), ({'a': 'drwxrwxrwt 1 0 0'}, 'a/b', None),
                ({'a': 'drwxrwxrwT+ 1 0 0'}, 'a/b', None), ({'a': 'drwxr-sr-x. 1 0 50'}, 'a/b', None),
                ({'a': 'drwxrwsr-x 1 0 50'}, 'a/b', 'a'), ({'a/b': 'drwxr-xr-x 1 1000 0'}, 'a/b', 'a/b'),
                ({'link': 'lrwxrwxrwx 1 1000 0'}, 'link/b', 'link'),
                # The directory of a link counts as much as what the link leads to.
                ({'theirs': 'drwxr-xr-x 1 1000 0'}, 'theirs/link/b', 'theirs'),
                ({'theirs': 'drwxr-xr-x 1 1000 0'}, 'up/b', 'theirs'),
                # Others can make it before the installer does.
                ({'a': 'drwxrwxrwt 1 0 0'}, 'a/new/x', 'a'), ({'a': 'drwxrwx--T 1 0 50'}, 'link/new', 'a'),
                ({'a': 'drwxr-xr-t 1 0 0'}, 'a/new', None), ({'': 'drwxrwxrwt 1 0 0'}, 'a/new', None)):
            with self.subTest(changed=changed, path=path):
                result = self.look(changed, f'''others_can_change "{self.root}/{path}"
case $? in 0) echo "$changeable" ;; 1) ;; *) echo "$changeable?" ;; esac''')
                self.assertEqual(result.stdout.strip(), f'{self.root}/{expected}' if expected else '', result.stderr)

    def test_what_the_installer_corrects_is_no_reason_to_stop(self):
        self.rust('1.95.0')
        disk = self.root / 'disk'
        for name in ('opt/netdata/usr/sbin', 'opt/netdata/usr/libexec/netdata/plugins.d', 'disk/theirs/nd', 'disk/nd/usr',
                     'srv/usr/sbin'):
            (self.root / name).mkdir(parents=True)
        open_directory, theirs = 'drwxrwxr-x 1 0 0', 'drwxr-xr-x 1 1000 0'
        for changed, prefix, links, expected in (
                ({'opt/netdata': open_directory, 'opt/netdata/usr': open_directory, 'opt/netdata/usr/sbin': open_directory,
                  'opt/netdata/usr/libexec/netdata/plugins.d': open_directory}, 'opt/netdata', {}, None),
                # Somebody else can have put a program there already.
                ({'opt/netdata': theirs}, 'opt/netdata', {}, 'opt/netdata'),
                ({'opt/netdata/usr/libexec/netdata/plugins.d': theirs}, 'opt/netdata', {},
                 'opt/netdata/usr/libexec/netdata/plugins.d'),
                ({'opt/netdata/usr': 'drwxrwxr-x 1 0 50'}, 'opt/netdata', {}, 'opt/netdata/usr'),
                ({'opt/netdata/usr': 'drwxrwxrwx 1 0 0'}, 'opt/netdata', {}, 'opt/netdata/usr'),
                ({'opt/netdata/usr': 'drwxrwxr-x+ 1 0 0'}, 'opt/netdata', {}, 'opt/netdata/usr'),
                ({'opt': open_directory}, 'opt/netdata', {}, 'opt'),
                # The prefix is on another disk.
                ({'disk/nd': open_directory}, 'link/netdata', {'link/netdata': disk / 'nd'}, None),
                ({'disk/theirs': theirs}, 'link/netdata', {'link/netdata': disk / 'theirs/nd'}, 'disk/theirs'),
                ({'disk/theirs': theirs}, 'opt/netdata', {'opt/netdata/usr/lib': disk / 'theirs/nd'}, 'disk/theirs'),
                # chown -R does not follow this one.
                ({'disk/nd': open_directory}, 'opt/netdata', {'opt/netdata/usr/lib/netdata': disk / 'nd'}, 'disk/nd'),
                # Any other directory can be one of the system. All of it counts, not only the part with the plugins.
                ({'srv': open_directory}, 'srv', {}, 'srv'), ({'srv/usr/sbin': open_directory}, 'srv', {}, 'srv/usr/sbin'),
                ({}, 'srv', {}, None)):
            with self.subTest(changed=changed, prefix=prefix, links=links):
                for name, target in links.items():
                    (self.root / name).parent.mkdir(exist_ok=True)
                    (self.root / name).symlink_to(target)
                result = self.look(changed, 'check_for_manager', NETDATA_PREFIX=str(self.root / prefix))
                for name in links:
                    (self.root / name).unlink()
                if expected:
                    self.assertIn(f"fatal I0021: Users other than root can change '{self.root / expected}'", result.stdout)
                else:
                    self.assertEqual((result.returncode, result.stdout), (0, ''), result.stderr)

    def test_programs_of_others_are_a_reason_to_stop(self):
        self.rust('1.95.0')
        prefix = self.root / 'opt/netdata'
        # Which ones: src/crates/nd-manager/tests/privileged/paths.rs
        result = self.look({}, 'programs_of_others() { echo /a; echo /b; }\ncheck_for_manager', NETDATA_PREFIX=str(prefix))
        self.assertIn("fatal I0021: Users other than root can change '/a'. ", result.stdout)

    def test_a_directory_for_everybody_stays_as_it_is(self):
        self.rust('1.95.0')
        result = self.look({'': 'drwxrwxrwt 1 0 0'}, 'check_for_manager', NETDATA_PREFIX=f'{self.root}/netdata')
        self.assertIn(f"fatal I0021: Users other than root can change '{self.root}'", result.stdout)
        self.assertIn('Use another --install-prefix.', result.stdout)
        self.assertNotIn('take the write permission', result.stdout)

    def test_a_relative_path_is_refused(self):
        self.rust('1.95.0')
        for prefix in ('./opt/netdata', 'opt/netdata'):
            self.assertIn(f"fatal I0025: The installation directory '{prefix}' is a relative path.",
                          self.check(NETDATA_PREFIX=prefix))

    def test_the_agent_needs_a_user_without_privileges(self):
        accounts = '''id() {
  for last; do :; done
  case "$last:$1:$2" in
    root:-u:root | toor:-u:toor | wheel:-g:wheel) echo 0 ;;
    nd:-u:nd | wheel:-u:wheel | netdata:-u:netdata | 1000:-u:1000) echo 1000 ;;
    nd:-g:nd | netdata:-g:netdata) echo 1000 ;;
    1000:-u:-n) echo nd ;;
    *) return 1 ;;
  esac
}
'''
        for user, expected in (('netdata', None), ('nd', None), ('root', 'privileges of root'), ('toor', 'privileges of root'),
                               ('wheel', 'privileges of root'), ('nobody2', 'does not exist'), ('1000', 'does not exist'),
                               ('', 'does not exist')):
            with self.subTest(user=user):
                output = self.shell(f'{accounts}check_user_for_manager "{user}"', NETDATA_PREFIX='/opt/netdata').stdout
                if expected:
                    self.assertRegex(output, f"^fatal I0023: The user '{user}' (has the )?{expected}")
                    self.assertIn("'/opt/netdata/etc/netdata/netdata.conf'", output)
                else:
                    self.assertEqual(output, '')
        # The installer creates this one.
        self.assertEqual(self.shell('id() { return 1; }\ncheck_user_for_manager netdata').stdout, '')


class PermissionTests(Shell):
    def install(self, prefix):
        files = {
            'usr/libexec/netdata/nd-manager': 0o775, 'usr/libexec/netdata/install-service.sh': 0o644,
            'usr/libexec/netdata/plugins.d/apps.plugin': 0o4750, 'usr/libexec/netdata/plugins.d/ndsudo': 0o4750,
            'usr/libexec/netdata/plugins.d/netflow-plugin': 0o755, 'usr/libexec/netdata/plugins.d/data': 0o6775,
            **{f'usr/libexec/netdata/plugins.d/{name}': 0o4750 for name in REPLACED},
            'usr/libexec/netdata/plugins.d/apps-jvm-reader': 0o750,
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
                'usr/libexec/netdata/plugins.d/apps-jvm-reader': 0o750,
                'usr/lib/netdata/nd-manager/policy.json': 0o644, 'usr/lib/netdata/nd-manager': 0o755,
                '': 0o755, 'usr': 0o755, 'usr/lib': 0o755, 'usr/libexec': 0o755, 'etc': 0o755,
                # Not for this program to decide.
                'etc/netdata': 0o775, 'etc/netdata/netdata.conf': 0o664}.items():
            with self.subTest(name=name):
                self.assertEqual(self.mode(prefix / name), oct(expected))
        self.assertEqual([name for name in REPLACED if (prefix / 'usr/libexec/netdata/plugins.d' / name).exists()], [])
        self.assertIn(f'chown -R -h root:root {prefix}/usr/libexec/netdata {prefix}/usr/lib/netdata\n', output)
        self.assertIn(f'chown root:nd {prefix}/usr/libexec/netdata/plugins.d/ndsudo\n', output)
        self.assertNotIn('warning', output)

    def test_every_program_of_the_build_can_be_executed(self):
        prefix = self.root / 'opt/netdata'
        plugins = prefix / 'usr/libexec/netdata/plugins.d'
        plugins.mkdir(parents=True)
        (prefix / 'usr/lib/netdata').mkdir(parents=True)
        (plugins.parent / 'nd-manager').touch()
        # The installer removes the others.
        programs = [name for name in installed_programs() if name not in REPLACED]
        # Fails if the search below stops finding them.
        for name in ('apps.plugin', 'apps-jvm-reader', 'netflow-plugin', 'go.d.plugin', 'ndsudo', 'system-info.sh'):
            self.assertIn(name, programs)
        for name in programs:
            (plugins / name).touch()
        result = self.shell('set_manager_permissions', NETDATA_PREFIX=str(prefix), NETDATA_GROUP='nd')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual([name for name in programs if self.mode(plugins / name) not in (oct(0o750), oct(0o755))], [])

    def test_replaced_plugins_are_not_built(self):
        options = (MODULES / 'NetdataOptions.cmake').read_text()
        for name in REPLACED:
            option = 'ENABLE_PLUGIN_' + name.removesuffix('.plugin').upper().replace('-', '_')
            with self.subTest(option=option):
                self.assertRegex(options, rf'cmake_dependent_option\({option} "[^"]*" \S+ "[^"]*;NOT ENABLE_ND_MANAGER" False\)')

    def test_directories_of_the_system_stay_as_they_are(self):
        prefix = self.root / 'usr/local'
        output = self.install(prefix)
        self.assertEqual([self.mode(prefix / name) for name in ('', 'usr', 'usr/lib')], [oct(0o775)] * 3)
        self.assertNotIn(f'root:root {prefix}\n', output)


def installed_programs():
    """The names of the programs that CMake installs into plugins.d on Linux."""
    names = set()
    for path in sorted(MODULES.glob('*.cmake')):
        text = re.sub(r'#.*', '', path.read_text())
        variables = dict(re.findall(r'set\((\w+) "?([\w.-]+)"?\)', text))
        # 'install(FILES ... PERMISSIONS OWNER_EXECUTE)' also installs programs.
        for kind, arguments in re.findall(r'(?:corrosion_)?install\(\s*(TARGETS|PROGRAMS|FILES)\s([^()]*)\)', text):
            words = arguments.split()
            if '${PLUGINS_DEST}' not in words or kind == 'FILES' and 'OWNER_EXECUTE' not in words:
                continue
            for word in words:
                if word in ('PERMISSIONS', 'COMPONENT', 'DESTINATION', 'RUNTIME'):
                    break
                name = re.sub(r'\$\{(\w+)\}', lambda match: variables.get(match[1], match[0]), word.strip('"').split('/')[-1])
                if word == '${EBPF_DEV_INSTALL_DEPENDS}':
                    continue
                if '$' in name:
                    raise AssertionError(f'{path.name}: cannot tell the name of {word}')
                names.add(name.removesuffix('.exe'))
    return sorted(names)


class ServiceTests(Shell):
    def commands(self, script, **env):
        """What is run to stop or start, with the processes that are left after each command."""
        prelude = '''
manager_pids() { cat "$TEST_STATE/manager" 2> /dev/null; }
agent_pids() { cat "$TEST_STATE/agent" 2> /dev/null; }
stop_netdata_on_pid() { echo "kill $1"; rm -f "$TEST_STATE/agent" "$TEST_STATE/manager"; }
sleep() { :; }
run_install_service_script() { [ -z "$TEST_SERVICE" ] || { NETDATA_STOP_CMD="$TEST_SERVICE stop"; }; }
tell() { echo "quietly: $*" >&3; }
run() { echo "$*"; [ -z "$TEST_WORKS" ] || rm -f "$TEST_STATE/agent" "$TEST_STATE/manager"; }
'''
        state = self.root / 'state'
        shutil.rmtree(state, ignore_errors=True)
        state.mkdir()
        for name in env.pop('running', '').split():
            (state / name).write_text('42\n')
        # Not every shell allows a function with this name.
        tools = self.root / 'tools'
        tools.mkdir(exist_ok=True)
        (tools / 'rc-service').write_text('#!/bin/sh\necho "rc-service $*"\n')
        (tools / 'rc-service').chmod(0o755)
        env = dict(dict(TEST_SERVICE='', TEST_WORKS='1', NETDATA_PREFIX='/opt/netdata',
                        PATH=f'{tools}:{os.environ["PATH"]}'), **env)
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
        # What crashed can still count as started, or start again.
        result = self.commands('exec 3>&1\nstop_before_manager', TEST_SERVICE='tell')
        self.assertEqual((result.returncode, result.stdout), (0, 'quietly: stop\n'), result.stderr)
        # Nothing may start next to it.
        result = self.commands('stop_before_manager', running='manager', TEST_SERVICE='sv', TEST_WORKS='')
        self.assertEqual((result.returncode, result.stdout),
                         (1, 'sv stop\n' + script + 'warning: Cannot stop the running netdata.\n'), result.stderr)

    # Only an nd-manager of root counts, and nothing runs as root here.
    AS_ROOT = 'cat() { command cat "$@" | sed "s/^Uid:.*/Uid: 0 0/"; }\n'

    def test_processes_are_found_without_other_programs(self):
        rename = 'printf "%s" "$1" > /proc/$$/comm; echo; read -r _'
        for name, function in (('nd-manager', 'manager_pids'), ('netdata', 'agent_pids')):
            with self.subTest(name=name):
                process = subprocess.Popen(['sh', '-c', rename, 'sh', name], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
                process.stdout.readline()
                script = f'pidof() {{ return 1; }}\nps() {{ return 1; }}\n{function}'
                found = [self.shell(before + script).stdout.split() for before in (self.AS_ROOT, '')]
                process.communicate(b'\n')
                self.assertIn(str(process.pid), found[0])
                if name == 'nd-manager' and os.getuid() != 0:
                    self.assertNotIn(str(process.pid), found[1])
                else:
                    self.assertIn(str(process.pid), found[1])

    def finds(self, pid, name):
        """Which of the functions that look for a process find this one."""
        def function(path, name):
            return re.search(rf'^{name}\(\) \{{.*?^\}}\n', (ROOT / path).read_text(), re.M | re.S)[0]

        pid_file = self.root / 'pid'
        pid_file.write_text(f'{pid}\n')
        archive, uninstaller = 'packaging/manager/archive/install.sh.in', 'packaging/installer/netdata-uninstaller.sh'
        parts = {
            'installer': f'{"manager" if name == "nd-manager" else "agent"}_pids | grep -qx {pid}',
            'init script': function('packaging/manager/archive/init.d', 'process') + f'process "{pid_file}" {name} > /dev/null',
            'archive': function(archive, 'has_ended') + function(archive, 'name_of') + f'[ "$(name_of {pid})" = {name} ]',
        }
        if name == 'netdata':
            parts['installer by number'] = f'pidisnetdata {pid}'
            parts['uninstaller'] = (function(uninstaller, 'has_ended') + function(uninstaller, 'pidisnetdata')
                                    + f'pidisnetdata {pid}')
            # It gives up after a while, and says so.
            parts['end of the Agent'] = (function(archive, 'has_ended') + function(archive, 'name_of')
                                         + function(archive, 'end_agent') + f'recorded_pid() {{ echo {pid}; }}\n'
                                         'kill() { :; }\nsleep() { :; }\n! end_agent')
        results = {part: self.shell(self.AS_ROOT + script) for part, script in parts.items()}
        for part, result in results.items():
            self.assertEqual(result.stderr, '', part)
        return {part for part, result in results.items() if result.returncode == 0}, set(parts)

    def test_ended_processes_do_not_count(self):
        # The first process of a container may never collect them. This one does not either, until the end of the test.
        rename = 'printf "%s" "$1" > /proc/$$/comm; echo; read -r _'
        for name in ('nd-manager', 'netdata'):
            with self.subTest(name=name):
                process = subprocess.Popen(['sh', '-c', rename, 'sh', name], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
                self.addCleanup(process.communicate)
                process.stdout.readline()
                found, all_parts = self.finds(process.pid, name)
                self.assertEqual(found, all_parts)
                process.stdin.write(b'\n')
                process.stdin.flush()
                os.waitid(os.P_PID, process.pid, os.WEXITED | os.WNOWAIT)
                self.assertEqual(Path(f'/proc/{process.pid}/comm').read_text(), f'{name}\n')
                self.assertEqual(self.finds(process.pid, name)[0], set())

    @unittest.skipUnless(platform.machine() in EXIT, 'the number of the system call is not known here')
    def test_a_process_has_ended_with_its_last_thread(self):
        # As if a slow disk held the others back after a signal.
        script = f'''import ctypes, sys, threading
open('/proc/self/comm', 'w').write(sys.argv[1])
threading.Thread(target=sys.stdin.readline).start()
ctypes.CDLL(None).syscall({EXIT.get(platform.machine())}, 0)
'''
        for name in ('nd-manager', 'netdata'):
            with self.subTest(name=name):
                process = subprocess.Popen([sys.executable, '-I', '-c', script, name], stdin=subprocess.PIPE)
                self.addCleanup(process.communicate)
                status = Path(f'/proc/{process.pid}/status')
                give_up_at = time.monotonic() + 20
                while 'State:\tZ' not in status.read_text():
                    self.assertLess(time.monotonic(), give_up_at)
                    time.sleep(0.01)
                self.assertIn('Threads:\t2\n', status.read_text())
                found, all_parts = self.finds(process.pid, name)
                self.assertEqual(found, all_parts)

    def test_processes_of_containers_do_not_count(self):
        # In a container, root may not read the links of other users.
        prelude = f'''cat() {{ case "$1" in /proc/{os.getpid()}/comm) echo netdata ;; */comm) ;; *) echo "$TEST_STATUS" ;; esac; }}
readlink() {{ case "$1" in /proc/self/*) echo own ;; *) echo "$TEST_LINK" ;; esac; }}
'''
        running = 'Name:\tnetdata\nState:\tS (sleeping)\n'
        for status, link, expected in ((running + 'NSpid:\t42', '', True), (running + 'NSpid:\t42\t7', '', False),
                                       # Before Linux 4.1.
                                       (running, 'own', True), (running, '', True), (running, 'other', False)):
            with self.subTest(status=status, link=link):
                result = self.shell(prelude + 'agent_pids', TEST_STATUS=status, TEST_LINK=link)
                self.assertEqual(result.stdout, f'{os.getpid()}\n' if expected else '', result.stderr)

    def test_the_agent_never_starts_without_nd_manager(self):
        for running, expected in (('', 1), ('agent', 1), ('manager', 1), ('manager agent', 0)):
            with self.subTest(running=running):
                result = self.commands('start_through_manager', running=running, TEST_WORKS='',
                                       NETDATA_START_CMD='service start')
                self.assertEqual((result.returncode, result.stdout), (expected, 'service start\n'), result.stderr)

    def test_openrc_forgets_a_crashed_agent(self):
        result = self.commands('start_through_manager', running='manager agent', TEST_WORKS='',
                               NETDATA_START_CMD='rc-service netdata start')
        self.assertEqual(result.stdout, 'rc-service --quiet netdata zap\nrc-service netdata start\n', result.stderr)

    def test_the_first_start_can_also_enable_the_service(self):
        for first, later in (('ln -s /etc/sv/netdata /var/service/netdata', 'sv start netdata'),
                             ('dinitctl enable netdata', 'dinitctl start netdata'),
                             ('systemctl start netdata', 'systemctl start netdata')):
            with self.subTest(first=first):
                result = self.commands('start_through_manager; echo "then: ${NETDATA_START_CMD}"', running='manager agent',
                                       TEST_WORKS='', NETDATA_START_CMD=first)
                self.assertEqual(result.stdout, f'{first}\nthen: {later}\n', result.stderr)

    def test_runit_needs_time_to_find_a_service(self):
        for tries, expected in ((0, 1), (4, 5), (99, 15)):
            with self.subTest(tries=tries):
                result = self.commands('sv() { n=$((${n:-0} + 1)); [ "$n" -gt "$TEST_TRIES" ]; }\n'
                                       'start_through_manager; echo "$n"', running='manager agent', TEST_WORKS='',
                                       TEST_TRIES=str(tries), NETDATA_START_CMD='sv start netdata')
                self.assertEqual(result.stdout, f'sv start netdata\n{expected}\n', result.stderr)

    def as_root(self):
        """The functions for a UID of 0. Bash does not let anybody change it."""
        functions = self.root / 'functions.sh'
        functions.write_text(FUNCTIONS.read_text().replace('"${UID}"', '0'))
        return functions

    def with_service_script(self):
        script = self.root / 'usr/libexec/netdata/install-service.sh'
        script.parent.mkdir(parents=True, exist_ok=True)
        script.touch()
        script.chmod(0o755)
        return self.root

    def test_a_service_that_cannot_be_installed_ends_version_3(self):
        script = self.with_service_script() / 'usr/libexec/netdata/install-service.sh'
        functions = self.as_root()
        for version, status, has_file, expected in (
                ('v3.0.0', 0, True, 'done\n'), ('v3.0.0', 2, True, 'warning'), ('v3.0.0', 4, True, 'fatal I0024: '),
                # With fakeroot, for example. Nothing starts an earlier Agent.
                ('v3.0.0', 4, False, 'warning'), ('v2.13.0', 0, True, 'done\n'), ('v2.13.0', 4, True, 'warning')):
            with self.subTest(version=version, status=status, has_file=has_file):
                self.version(version)
                script.write_text(f'#!/bin/sh\necho "$*" > "{self.root}/arguments"\nexit {status}\n')
                script.chmod(0o755)
                result = self.shell(f'has_service_file() {{ {str(has_file).lower()}; }}\n'
                                    'if install_netdata_service; then echo done; else echo without; fi',
                                    functions=functions, NETDATA_PREFIX=str(self.root), tmpdir=str(self.root))
                self.assertIn(expected, result.stdout, result.stderr)
                self.assertEqual('fatal' in result.stdout, 'fatal' in expected)
                self.assertEqual('without\n' in result.stdout, not has_file)
                if 'fatal' in expected:
                    self.assertIn('Remove the cause, then run the installer again.', result.stdout)
                self.assertEqual('--enable-on-start' in (self.root / 'arguments').read_text(), version == 'v3.0.0')

    def test_an_update_does_not_enable_a_service(self):
        # dinit can run one that is not enabled. If the Agent ran without a service, it gets one.
        for started, expected in ((True, ''), (False, '--enable-on-start')):
            with self.subTest(started=started):
                result = self.commands(f'''run_install_service_script() {{ NETDATA_STOP_CMD="dinitctl stop netdata"; options="$*"; }}
dinitctl() {{ {str(started).lower()}; }}
stop_before_manager > /dev/null
service_status=0
install_netdata_service
echo "options: $options"''', functions=self.as_root(), running='agent', NETDATA_PREFIX=str(self.with_service_script()))
                self.assertEqual(result.stdout, f'options: {expected}\n', result.stderr)

    def test_the_installer_says_what_to_do_after_a_failure(self):
        for code in ('I0022', 'I000D'):
            lines = [line for line in INSTALLER.splitlines() if line.endswith(code) and 'manager' in line]
            self.assertTrue(lines)
            for line in lines:
                self.assertIn('${UNFINISHED_INSTALLATION}', line)

    def test_the_installer_keeps_the_order(self):
        order = ['  check_for_manager\n', '  check_user_for_manager "${NETDATA_USER}"\n', 'if ! run ${cmake} --build', '  set_manager_permissions ||',
                 '    stop_before_manager ||', 'install_netdata_service ||', '    start_through_manager ||']
        places = [INSTALLER.index(text) for text in order]
        self.assertEqual(places, sorted(places))


class ServiceScriptTests(Shell):
    """install-service.sh with the directories of a system with runit or dinit, and commands that only write down."""

    def setUp(self):
        super().setUp()
        self.tools = self.root / 'tools'
        self.files = self.root / 'files'
        for name in ('tools', 'run', 'etc', 'files/runit', 'files/dinit'):
            (self.root / name).mkdir(parents=True)
        # Not that of this system.
        self.tool('systemctl', 'echo offline')
        (self.files / 'runit/run').write_text('#!/bin/sh\n')
        (self.files / 'dinit/netdata').write_text('type = process\n')
        self.tool('install', f"""[ -z "$TEST_READ_ONLY" ] || exit 1
for last; do from=$to; to=$last; done; mkdir -p "$(dirname "$to")"; cp "$from" "$to" """)
        self.script = self.root / 'install-service.sh'
        text = SERVICE_SCRIPT.read_text()
        self.script.write_text(re.sub(r'(?<=[ "\'])/(etc|run|var|service|lib|usr/libexec)(?=[/ "\';])', f'{self.root}/\\1', text))

    def tool(self, name, script=''):
        (self.tools / name).write_text(f'#!/bin/sh\n{script}\n')
        (self.tools / name).chmod(0o755)

    def install(self, *options, **env):
        result = subprocess.run(['sh', str(self.script), '--source', str(self.files), '--cmds', *options],
                                capture_output=True, text=True,
                                env=dict(PATH=f'{self.tools}:/usr/bin:/bin', TEST_LOG=str(self.root / 'log'), **env))
        found = re.search("NETDATA_START_CMD='(.*)'", result.stdout)
        return result.returncode, found[1] if found else None, result.stderr

    def test_runit(self):
        for name in ('etc/sv', 'var/service', 'run/runit'):
            (self.root / name).mkdir(parents=True)
        self.tool('runsvdir')
        self.tool('runit')
        link = self.root / 'var/service/netdata'
        enables = f'ln -s {self.root}/etc/sv/netdata {link}'
        # The link starts it. Without it, 'sv start' cannot work, also not in a later run of the installer.
        for _ in range(2):
            self.assertEqual(self.install('--enable-on-start')[:2], (0, enables))
            self.assertFalse(link.is_symlink())
        self.assertIn('/etc/sv/netdata', enables)
        self.assertTrue((self.root / 'etc/sv/netdata/run').is_file())
        subprocess.run(enables.split(), check=True)
        self.assertEqual(self.install('--enable-on-start')[:2], (0, 'sv start netdata'))
        # As before without the option.
        link.unlink()
        shutil.rmtree(self.root / 'etc/sv/netdata')
        self.assertEqual(self.install()[:2], (0, 'sv start netdata'))
        self.assertTrue(link.is_symlink())

    def test_dinit(self):
        boot = self.root / 'etc/dinit.d/boot.d'
        boot.mkdir(parents=True)
        self.tool('dinitctl', """echo "$*" >> "$TEST_LOG"
case "$1" in reload) exit "${TEST_RELOAD:-0}" ;; is-started) exit "${TEST_STARTED:-1}" ;; esac""")
        log = self.root / 'log'

        def calls(*options, **env):
            log.write_text('')
            return *self.install(*options, **env)[:2], log.read_text().splitlines()

        with socket.socket(socket.AF_UNIX) as control:
            control.bind(str(self.root / 'run/dinitctl'))
            for _ in range(2):
                status, start, called = calls('--enable-on-start')
                self.assertEqual((status, start), (0, 'dinitctl enable netdata'))
                self.assertNotIn('enable netdata', called)
                self.assertIn('reload netdata', called)
            self.assertEqual((self.root / 'etc/dinit.d/netdata').read_text(), 'type = process\n')
            (boot / 'netdata').symlink_to('../netdata')
            self.assertEqual(calls('--enable-on-start'), (0, 'dinitctl start netdata', ['reload netdata']))
            # It keeps the earlier command while that runs.
            for started, expected in (('0', True), ('1', False)):
                errors = self.install('--enable-on-start', TEST_RELOAD='1', TEST_STARTED=started)[2]
                self.assertEqual('dinit cannot read the new service file' in errors, expected, errors)
            (self.root / 'etc/dinit.d/netdata').unlink()
            self.assertEqual(calls()[:2], (0, 'dinitctl start netdata'))
            self.assertIn('enable netdata', log.read_text().splitlines())
            self.assertEqual(self.install(TEST_READ_ONLY='1')[0], 4)
        # Nothing starts where dinit does not run.
        (self.root / 'run/dinitctl').unlink()
        (self.root / 'etc/dinit.d/netdata').unlink()
        self.assertIn('-o enable netdata', calls('--type', 'dinit', '--enable-on-start')[2])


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
                    'dinit/netdata': [f'command = {command}', 'type = process'],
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

    def test_openrc_finds_an_nd_manager_without_a_supervisor(self):
        result, stage = self.build(str(self.root))
        self.assertEqual(result.returncode, 0, result.stderr)
        text = (stage / str(self.root)[1:] / self.SYSTEM_FILES / 'openrc/init.d/netdata')
        text = (text if text.exists() else stage / self.SYSTEM_FILES / 'openrc/init.d/netdata').read_text()
        program = self.root / 'usr/libexec/netdata/nd-manager'
        program.parent.mkdir(parents=True)
        shutil.copy(shutil.which('sleep'), program)
        process = subprocess.Popen([program, '60'])
        self.addCleanup(process.wait)
        self.addCleanup(process.kill)
        script = self.root / 'openrc'
        script.write_text(text)
        # The installer replaces the file before the service starts again.
        for change in (lambda: None, program.unlink, lambda: shutil.copy(shutil.which('sleep'), program)):
            change()
            result = subprocess.run(['sh', '-c', f'. "{script}"; manager_pid'], capture_output=True, text=True)
            self.assertEqual(result.stdout, f'{process.pid}\n', result.stderr)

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


class EarlierInstallationTests(unittest.TestCase):
    """Which installation the scripts of the packages and the archive take for the one in use."""
    def used(self, program, named, may_look):
        """With an Agent that runs this program, and a service that names another one."""
        with tempfile.TemporaryDirectory(prefix='netdata-earlier-') as temp:
            static = Path(temp).resolve() / 'opt/netdata'
            static.mkdir(parents=True)
            program = Path(temp).resolve() / program
            program.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(shutil.which('sleep'), program)
            process = subprocess.Popen([str(program), '60'])
            try:
                script = f'''static={static}
. "{ROOT}/packaging/manager/common.sh"
static={static}
systemd_runs() {{ return 1; }}
recorded_pid() {{ echo {process.pid}; }}
grep() {{ echo "{Path(temp).resolve()}/{named}"; }}
readlink() {{ case "$1" in -f) command readlink "$@" ;; *) {"command readlink" if may_look else "false"} "$@" ;; esac; }}
used_installation'''
                result = subprocess.run(['sh', '-ec', script], capture_output=True, text=True)
                self.assertEqual((result.returncode, result.stderr), (0, ''))
                return result.stdout.strip()
            finally:
                process.kill()
                process.wait()

    def test_the_one_that_runs(self):
        static, other = 'opt/netdata/bin/srv/netdata', 'usr/sbin/netdata'
        # In a container, root may not read the links of other users.
        for may_look in (True, False):
            for program, named, expected in ((static, other, 'static'), (other, static, 'other'), (static, static, 'static'),
                                             # A script that has started it, for example.
                                             ('bin/sh', static, 'static'), ('bin/sh', other, 'other')):
                with self.subTest(program=program, named=named, may_look=may_look):
                    self.assertEqual(self.used(program, named, may_look), expected)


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
