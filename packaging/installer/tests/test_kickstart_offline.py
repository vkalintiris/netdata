# SPDX-License-Identifier: GPL-3.0-or-later
"""kickstart --prepare-offline-install-source, and the options that keep only harmless characters."""
from hashlib import sha256
import os
from pathlib import Path
import re
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / 'kickstart.sh'
SOURCE = SCRIPT.read_text()


def sanitize_string(value):
    function = re.search(r'^sanitize_string\(\) \{\n.*?^}', SOURCE, re.M | re.S).group()
    script = 'warning() { :; }\n' + function + '\nsanitize_string "$1"'
    return subprocess.run(['sh', '-c', script, 'sh', value], check=True, capture_output=True, text=True).stdout[:-1]


class SanitizeTest(unittest.TestCase):
    def test_what_options_need_stays(self):
        for value in ('room-1,room-2', '--local-files /srv/some_dir --jobs=2'):
            self.assertEqual(value, sanitize_string(value))

    def test_shell_syntax_goes(self):
        self.assertEqual('a', sanitize_string('a;&|<>()$`"\'\\*?[]{}!#~\n'))


class PrepareTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.mirror = self.root / 'mirror'
        self.mirror.mkdir()
        (self.root / 'work').mkdir()

    def publish(self, *names, directory=None):
        directory = directory or self.mirror
        directory.mkdir(parents=True, exist_ok=True)
        manifest = ''
        for name in (*names, 'Version'):
            data = f'{name}\n'.encode()
            (directory / name).write_bytes(data)
            manifest += f'{name} {len(data)} {sha256(data).hexdigest()}\n'
        (directory / 'Manifest').write_text(manifest)

    def prepare(self, target, *options, script=SCRIPT, prefix=True):
        environment = {
            'PATH': os.environ['PATH'],
            'HOME': str(self.root),
            'TMPDIR': str(self.root),
            'DISABLE_TELEMETRY': '1',
        }
        if prefix:
            environment['NETDATA_ARTIFACT_URL_PREFIX'] = f'file://{self.mirror}'
        command = ['sh', str(script), '--non-interactive', '--prepare-offline-install-source', target, *options]
        return subprocess.run(command, cwd=self.root / 'work', env=environment, capture_output=True, text=True)

    def fetched(self, target):
        return sorted(path.name for path in (self.root / 'work' / target).glob('netdata-*'))

    def test_the_target_is_the_directory_that_was_given(self):
        self.publish('netdata-x86_64-latest.gz.run')
        for target in ('./netdata-offline', str(self.root / 'elsewhere')):
            with self.subTest(target=target):
                result = self.prepare(target)
                self.assertEqual(0, result.returncode, result.stderr)
                self.assertEqual(['netdata-x86_64-latest.gz.run'], self.fetched(target))
        self.assertEqual(['netdata-offline'], os.listdir(self.root / 'work'))

    def test_an_unsafe_target_is_refused(self):
        self.publish('netdata-x86_64-latest.gz.run')
        result = self.prepare('./$(id)')
        self.assertNotEqual(0, result.returncode)
        self.assertEqual([], os.listdir(self.root / 'work'))

    def test_architectures(self):
        archives = ['netdata-aarch64-latest.gz.run', 'netdata-x86_64-latest.gz.run']
        releases = ['netdata-release-aarch64-latest.tar', 'netdata-release-x86_64-latest.tar']
        self.publish(*archives, *releases, 'netdata-x86_64-latest.msi')
        x86_64 = ('--offline-architecture', 'x86_64')
        aarch64 = ('--offline-architecture', 'aarch64')
        for number, (options, expected) in enumerate((
            ((), archives + releases),
            (x86_64, [archives[1], releases[1]]),
            (x86_64 + aarch64, archives + releases),
        )):
            with self.subTest(options=options):
                result = self.prepare(f'./{number}', *options)
                self.assertEqual(0, result.returncode, result.stderr)
                self.assertEqual(sorted(expected), self.fetched(str(number)))

    def test_armv6l_gets_version_2_from_another_place(self):
        host = self.root / 'host'
        script = self.root / 'kickstart.sh'
        address = 'RELEASE_ARTIFACT_URL_PREFIX="https://artifacts.netdata.cloud"'
        self.assertEqual(1, SOURCE.count(address))
        script.write_text(SOURCE.replace(address, f'RELEASE_ARTIFACT_URL_PREFIX="file://{host}"'))
        new = ['netdata-release-x86_64-latest.tar', 'netdata-x86_64-latest.gz.run']
        self.publish(*new, directory=host / 'nightly/latest')
        (host / 'nightly/latest/Version').write_text('v3.0.0-7-nightly\n')
        manifest = host / 'nightly/latest/Manifest'
        lines = [line for line in manifest.read_text().splitlines() if not line.startswith('Version ')]
        manifest.write_text('\n'.join(lines) + '\n')
        self.publish('netdata-armv6l-latest.gz.run', 'netdata-x86_64-latest.gz.run', directory=host / 'stable/2')
        x86_64 = ('--offline-architecture', 'x86_64')
        armv6l = ('--offline-architecture', 'armv6l')
        for number, (options, expected, is_told) in enumerate((
            (armv6l, ['netdata-armv6l-latest.gz.run'], False),
            (armv6l + x86_64, new, True),
            ((), new, True),
            (x86_64, new, False),
        )):
            with self.subTest(options=options):
                result = self.prepare(f'./{number}', *options, script=script, prefix=False)
                self.assertEqual(0, result.returncode, result.stderr)
                self.assertEqual(expected, self.fetched(str(number)))
                self.assertEqual(is_told, 'nothing is prepared for them' in result.stderr, result.stderr)

    def test_nothing_for_the_architecture_is_an_error(self):
        self.publish('netdata-x86_64-latest.gz.run')
        result = self.prepare('./offline', '--offline-architecture', 'armv7l')
        self.assertNotEqual(0, result.returncode)
        self.assertIn('static build for', result.stderr)


if __name__ == '__main__':
    unittest.main()
