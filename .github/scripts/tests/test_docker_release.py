# SPDX-License-Identifier: GPL-3.0-or-later
"""The scripts that prepare the signed release for its image, and check the files of the image."""
import io
import os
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
