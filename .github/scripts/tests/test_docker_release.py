# SPDX-License-Identifier: GPL-3.0-or-later
"""The scripts that prepare the signed release for its image, and check the files of the image."""
import io
import os
import re
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parents[1]


class DockerReleaseTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        with tarfile.open(self.root / 'release.tar', 'w') as archive:
            for name, data in (('index.json', b'{}'), ('blobs/sha256/1', b'one')):
                entry = tarfile.TarInfo(name)
                entry.size, entry.mode = len(data), 0o644
                archive.addfile(entry, io.BytesIO(data))
        (self.root / 'programs').mkdir()
        # As the artifact of another job has it.
        (self.root / 'programs/nd-manager').write_text('program')
        (self.root / 'programs/nd-manager').chmod(0o644)

    def prepare(self, programs='programs', out='out'):
        return subprocess.run([SCRIPTS / 'docker-release.sh', 'release.tar', programs, out], cwd=self.root,
                              env=dict(os.environ, GITHUB_OUTPUT=str(self.root / 'outputs')),
                              capture_output=True, text=True)

    def test_the_contexts_have_the_release_and_the_program(self):
        result = self.prepare()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.root / 'outputs').read_text(),
                         f'contexts<<END\nprograms={self.root}/out/programs\nrelease={self.root}/out/release\nEND\n')
        self.assertEqual((self.root / 'out/release/blobs/sha256/1').read_text(), 'one')
        self.assertEqual((self.root / 'out/programs/nd-manager').stat().st_mode & 0o777, 0o755)

    def test_a_missing_program_gives_no_contexts(self):
        (self.root / 'empty').mkdir()
        self.assertNotEqual(self.prepare('empty').returncode, 0)
        self.assertFalse((self.root / 'outputs').exists())

    def test_a_directory_that_would_be_another_context_is_refused(self):
        for out in ('a,b', 'a\nb'):
            with self.subTest(out=out):
                self.assertIn('cannot be the name of a context', self.prepare(out=out).stderr)

    def check(self, variant, docker='exit 0'):
        binaries = self.root / 'bin'
        binaries.mkdir(exist_ok=True)
        (binaries / 'docker').write_text(f'#!/bin/sh\nprintf "%s\\n" "$@" > {self.root}/called\n{docker}\n')
        (binaries / 'docker').chmod(0o755)
        return subprocess.run([SCRIPTS / 'docker-check-files.sh', 'image:test', variant],
                              env=dict(os.environ, PATH=f'{binaries}:{os.environ["PATH"]}'),
                              capture_output=True, text=True)

    def test_what_an_image_has_and_has_not(self):
        self.check('regular')
        script = (self.root / 'called').read_text().split('\n-euc\n', 1)[1].rsplit('\nsh\n', 1)[0]
        plugins, conf, data = 'usr/libexec/netdata/plugins.d', 'usr/lib/netdata/conf.d', 'usr/share/netdata/topology-ip-intel'
        everywhere = ['usr/sbin/netdata', 'usr/sbin/nd-manager', *(f'{plugins}/{name}.plugin' for name in ('apps', 'go.d', 'ha', 'wmi')),
                      *(f'{conf}/{name}.conf' for name in ('ha', 'ha/group', 'health.d/ha', 'health.d/dem')),
                      *(f'{data}/{name}' for name in ('README.md', 'topology-ip-asn.mmdb', 'topology-ip-geo.mmdb', 'topology-ip-intel.json'))]
        dem = [f'{plugins}/dem.plugin', 'usr/libexec/netdata/netdata-dem-runtime.sh', f'{conf}/dem.conf']
        privileged = 'opt/netdata-release/some.plugin'
        for number, (variant, change, problem) in enumerate((
            ('regular', None, None), ('dem', None, None),
            *((variant, name, name.rsplit('/', 1)[1]) for variant in ('regular', 'dem') for name in everywhere),
            *(('dem', name, name) for name in dem), *(('regular', '+' + name, 'only for the variant dem') for name in dem),
            ('regular', '+opt/netdata-dem-runtime/x', 'it has the browser runtime'),
            ('regular', 'setuid', privileged), ('regular', 'setgid', privileged),
        )):
            with self.subTest(variant=variant, change=change):
                root = self.root / f'image{number}'
                files = set(everywhere + [privileged] + (dem if variant == 'dem' else []))
                files = files | {change[1:]} if change and change[0] == '+' else files - {change}
                for name in files:
                    path = root / name
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_text('x')
                    path.chmod(0o755)
                if change in ('setuid', 'setgid'):
                    (root / privileged).chmod(0o4755 if change == 'setuid' else 0o2755)
                result = subprocess.run(['sh', '-euc', re.sub(r'(?<![\w}*])/(usr|opt)/', rf'{root}/\1/', script), 'sh', variant],
                                        capture_output=True, text=True)
                self.assertEqual(result.returncode, 1 if problem else 0, result.stdout + result.stderr)
                self.assertIn(problem or '', result.stdout)

    def test_the_check_reaches_no_network_and_fails_with_its_container(self):
        for variant in ('regular', 'dem'):
            self.assertEqual(self.check(variant).returncode, 0)
            called = (self.root / 'called').read_text()
            self.assertIn('--network=none\n', called)
            self.assertIn('--pull=never\n', called)
            self.assertTrue(called.endswith(f'sh\n{variant}\n'))
        self.assertNotEqual(self.check('regular', 'exit 1').returncode, 0)
        self.assertEqual(self.check('other').returncode, 2)


if __name__ == '__main__':
    unittest.main()
