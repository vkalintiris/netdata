# SPDX-License-Identifier: GPL-3.0-or-later
"""The script that decides between the old build and the one with nd-manager."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / 'release-kind.sh'
SOURCE = Path('src/crates/nd-manager/src/configuration.rs')
PUBLISHES = {'event': 'workflow_dispatch', 'project': 'netdata/netdata', 'type': 'nightly',
             'registry': 'registry.example.com/netdata/agent', 'storage': 'registry'}


class ReleaseKindTest(unittest.TestCase):
    def kind(self, version, *arguments, **given):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / 'packaging').mkdir()
            (root / 'packaging/version').write_text(version + '\n')
            (root / SOURCE.parent).mkdir(parents=True)
            (root / SOURCE).write_text(f'const SOURCE: &str = "{PUBLISHES["registry"]}";\n')
            output = root / 'output'
            result = subprocess.run([SCRIPT, *arguments, *(f'{name}={value}' for name, value in given.items())],
                                    cwd=root, env=dict(os.environ, GITHUB_OUTPUT=str(output)), capture_output=True,
                                    text=True)
            if result.returncode:
                self.assertFalse(output.exists(), 'a failure must not leave a decision')
                return result.stderr
            return dict(line.split('=', 1) for line in output.read_text().splitlines())

    def test_the_major_version_decides(self):
        for version, major, managed in (
            ('v2.13.1', '2', 'false'), ('v2.13.0-724-nightly', '2', 'false'), ('v2.14.0-rc1', '2', 'false'),
            ('2.99.99', '2', 'false'), ('v3.0.0', '3', 'true'), ('v3.0.0-1-nightly', '3', 'true'),
            ('v10.2.3', '10', 'true'), ('v30.0.0', '30', 'true'),
        ):
            with self.subTest(version=version):
                self.assertEqual(self.kind(version), {'major': major, 'managed': managed, 'publishes': 'false'})

    def test_what_is_no_version_is_refused(self):
        for version in ('', 'v3', 'latest', '3.x.0', 'v3.0.0 v2.0.0', 'v3.0.0\nmanaged=false'):
            with self.subTest(version=version):
                self.assertIn('which is not a version', self.kind(version))

    def test_only_a_release_run_of_the_project_publishes(self):
        for change, publishes in (
            ({}, 'true'), ({'type': 'release'}, 'true'),
            ({'event': 'pull_request', 'type': ''}, 'false'), ({'event': 'push', 'type': ''}, 'false'),
            ({'project': 'somebody/netdata'}, 'false'), ({'project': 'somebody/netdata', 'registry': ''}, 'false'),
        ):
            with self.subTest(change=change):
                self.assertEqual(self.kind('v3.0.0', **{**PUBLISHES, **change})['publishes'], publishes)

    def test_version_2_needs_no_settings(self):
        for change in ({}, {'registry': '', 'storage': ''}, {'type': 'release-candidate'}, {'type': 'devel'}):
            with self.subTest(change=change):
                self.assertEqual(self.kind('v2.14.0', **{**PUBLISHES, **change}),
                                 {'major': '2', 'managed': 'false', 'publishes': 'false'})

    def test_version_3_does_not_start_with_half_of_its_settings(self):
        for change, reason in (
            ({'registry': ''}, 'AGENT_RELEASES_REGISTRY'), ({'storage': ''}, 'AGENT_RELEASES_STORAGE'),
            ({'registry': 'elsewhere.example.com/agent'}, 'nd-manager looks for releases in'),
            ({'type': 'devel'}, "'devel'"), ({'type': 'release-candidate'}, "'release-candidate'"),
            ({'type': ''}, "''"),
        ):
            with self.subTest(change=change):
                self.assertIn(reason, self.kind('v3.0.0', **{**PUBLISHES, **change}))

    def test_the_registry_in_the_source_can_be_read(self):
        self.assertRegex((SCRIPT.parents[2] / SOURCE).read_text(), r'(?m)^const SOURCE: &str = "[^"]+";$')

    def test_unknown_arguments_are_refused(self):
        for argument in ('publish=true', 'event', '=x'):
            with self.subTest(argument=argument):
                self.assertIn('usage', self.kind('v2.0.0', argument))


if __name__ == '__main__':
    unittest.main()
