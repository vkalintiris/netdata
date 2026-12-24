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

    def publish(self, *names):
        manifest = ''
        for name in (*names, 'Version'):
            data = f'{name}\n'.encode()
            (self.mirror / name).write_bytes(data)
            manifest += f'{name} {len(data)} {sha256(data).hexdigest()}\n'
        (self.mirror / 'Manifest').write_text(manifest)

    def prepare(self, target, *options):
        environment = {
            'PATH': os.environ['PATH'],
            'HOME': str(self.root),
            'TMPDIR': str(self.root),
            'DISABLE_TELEMETRY': '1',
            'NETDATA_ARTIFACT_URL_PREFIX': f'file://{self.mirror}',
        }
        command = ['sh', str(SCRIPT), '--non-interactive', '--prepare-offline-install-source', target, *options]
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

    def test_nothing_for_the_architecture_is_an_error(self):
        self.publish('netdata-x86_64-latest.gz.run')
        result = self.prepare('./offline', '--offline-architecture', 'armv7l')
        self.assertNotEqual(0, result.returncode)
        self.assertIn('static build for', result.stderr)


if __name__ == '__main__':
    unittest.main()
