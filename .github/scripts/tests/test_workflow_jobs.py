# SPDX-License-Identifier: GPL-3.0-or-later
"""Which jobs of the release workflows run, for each event and major version, also after another job failed.

This evaluates the conditions of the jobs as GitHub documents them. It runs no step: steps() has what those would say.
GitHub does not document whether a job sees the skipped jobs before the ones that it needs, so everything has to hold
either way.
"""
from functools import lru_cache
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import unittest

from ruamel.yaml import YAML

ROOT = Path(__file__).resolve().parents[3]
WORKFLOWS = ROOT / '.github/workflows'
REGISTRY = 'registry.example.com/agent'
TOKEN = re.compile(r"\s*(?:(?P<text>'(?:[^']|'')*')|(?P<number>\d+)|(?P<name>[A-Za-z_][\w.-]*)|"
                   r"(?P<sign>&&|\|\||==|!=|[!(),]))")


@lru_cache(None)
def load(name):
    with (WORKFLOWS / name).open() as stream:
        return YAML(typ='safe').load(stream)


def equal(left, right):
    if isinstance(left, str) and isinstance(right, str):
        return left.lower() == right.lower()
    if type(left) is type(right):
        return left == right

    def number(value):
        try:
            return float(value or 0)
        except ValueError:
            return float('nan')
    return number(left) == number(right)


class Expression:
    """The part of the expression language that these workflows use. It refuses the rest."""

    def __init__(self, text, lookup, functions):
        text = str(text).strip()
        if text.startswith('${{') and text.endswith('}}'):
            text = text[3:-2]
        text = text.strip()
        self.tokens, position = [], 0
        while position < len(text):
            match = TOKEN.match(text, position)
            if not match:
                raise ValueError(f'cannot read {text[position:]!r}')
            self.tokens.append((match.lastgroup, match[match.lastgroup]))
            position = match.end()
        self.lookup, self.functions = lookup, functions

    def value(self):
        result = self.either()
        if self.tokens:
            raise ValueError(f'cannot read {self.tokens}')
        return result

    def accept(self, *signs):
        if self.tokens and self.tokens[0] in [('sign', sign) for sign in signs]:
            return self.tokens.pop(0)[1]
        return None

    def either(self):
        result = self.both()
        while self.accept('||'):
            other = self.both()
            result = result or other
        return result

    def both(self):
        result = self.compared()
        while self.accept('&&'):
            other = self.compared()
            result = result and other
        return result

    def compared(self):
        result = self.single()
        while sign := self.accept('==', '!='):
            result = equal(result, self.single()) == (sign == '==')
        return result

    def single(self):
        if self.accept('!'):
            return not self.single()
        if self.accept('('):
            result = self.either()
            if not self.accept(')'):
                raise ValueError('a bracket is open')
            return result
        kind, text = self.tokens.pop(0)
        if kind == 'text':
            return text[1:-1].replace("''", "'")
        if kind == 'number':
            return int(text)
        if kind != 'name':
            raise ValueError(f'unexpected {text!r}')
        if self.accept('('):
            arguments = []
            while not self.accept(')'):
                arguments.append(self.either())
                self.accept(',')
            return self.functions[text](*arguments)
        return {'true': True, 'false': False}.get(text, self.lookup(text) if text not in ('true', 'false') else None)


def steps(run):
    """What the steps of the jobs say in this run."""
    changed = 'true' if run.changed else 'false'
    kind = run.kind()
    publish = kind['managed'] == 'true' and run.inputs.get('publish') is True
    plan = {'publish': str(publish).lower(), 'mode': 'release' if publish else 'trial', 'version': run.version}
    return {
        'kind': kind, 'check-run': {'run': changed, 'regular': changed}, 'check-dem': {'dem': changed},
        'check-stock-files': {'any_modified': changed}, 'check-source-files': {'any_modified': changed},
        'plan': plan, 'publish': {'digest': 'sha256:0'},
        'target': {'run': 'true', 'version': run.inputs.get('version'), 'type': run.inputs.get('type')},
    }


class Run:
    """One run of a workflow. After it, 'results' has every job, those of a called workflow as CALLER/JOB."""

    def __init__(self, workflow, version, event, inputs=None, *, project='netdata/netdata',
                 registry=REGISTRY, changed=True, fails=(), sees_all=True, caller=None, before=()):
        self.workflow, self.version, self.event, self.inputs = workflow, version, event, inputs or {}
        self.project, self.registry, self.changed, self.fails = project, registry, changed, frozenset(fails)
        self.sees_all, self.caller, self.before = sees_all, caller, list(before)
        self.jobs, self.results, self.outputs, self.own = load(workflow)['jobs'], {}, {}, {}
        for name in self.jobs:
            self.job(name)
        called = load(workflow)['on'].get('workflow_call') or {}
        self.called_outputs = {name: self.evaluate(output['value'], None)
                               for name, output in (called.get('outputs') or {}).items()}

    def __repr__(self):
        return f'{self.workflow} {self.version} {self.event} {self.inputs.get("type", "")} sees_all={self.sees_all}'

    def kind(self):
        given = {'event': self.event, 'project': self.project, 'type': self.inputs.get('type', ''),
                 'registry': self.registry, 'storage': 'registry'} if self.workflow == 'build.yml' else {}
        return release_kind(self.version, tuple(given.items()))

    def ran(self):
        return {name for name, result in self.results.items() if result != 'skipped'}

    def needs(self, name):
        needs = self.jobs[name].get('needs', [])
        return [needs] if isinstance(needs, str) else needs

    def ancestors(self, name):
        found = set()
        for need in self.needs(name):
            found |= {need} | self.ancestors(need)
        return found

    def evaluate(self, text, job):
        def lookup(path):
            first, *rest = path.split('.')
            if first == 'needs':
                need = rest[0]
                assert need in self.needs(job), f'{self.workflow}: {job} asks for {need}, which it does not need'
                return self.own[need] if rest[1] == 'result' else self.outputs[need].get('.'.join(rest[2:]), '')
            if first == 'jobs':
                return self.outputs[rest[0]].get('.'.join(rest[2:]), '')
            if first == 'inputs':
                return self.inputs.get(rest[0])
            if path.startswith('github.event.inputs.'):
                return self.root().inputs.get(rest[2]) if self.event == 'workflow_dispatch' else None
            if first == 'steps':
                return steps(self).get(rest[0], {}).get('.'.join(rest[2:]), '')
            if first == 'vars':
                return {'AGENT_RELEASES_REGISTRY': self.registry}.get(rest[0], '')
            known = {'github.event_name': self.event, 'github.repository': self.project, 'github.run_id': '1',
                     'github.sha': '0' * 40, 'github.ref': 'refs/heads/master'}
            return known[path]

        seen = [self.own[name] for name in (self.ancestors(job) if self.sees_all else self.needs(job))] if job else []
        failed = 'failure' in [self.own[name] for name in self.ancestors(job)] if job else False
        if self.sees_all:
            seen += self.before
            failed = failed or 'failure' in self.before
        functions = {'always': lambda: True, 'cancelled': lambda: False, 'failure': lambda: failed,
                     'success': lambda: all(result == 'success' for result in seen),
                     'startsWith': lambda text, start: str(text).startswith(start),
                     'format': lambda text, *values: re.sub(r'\{(\d+)\}', lambda match: str(values[int(match[1])]),
                                                            text)}
        return Expression(text, lookup, functions).value()

    def root(self):
        return self.caller.root() if self.caller else self

    def job(self, name):
        if name in self.own:
            return
        for need in self.needs(name):
            self.job(need)
        job = self.jobs[name]
        condition = str(job.get('if', 'success()'))
        if not re.search(r'\b(success|failure|always|cancelled)\(\)', condition):
            condition = 'success() && (' + re.sub(r'^\$\{\{(.*)\}\}$', r'\1', condition.strip(), flags=re.S) + ')'
        self.outputs[name] = {}
        inner = None
        if not self.evaluate(condition, name):
            result = 'skipped'
        elif name in self.fails:
            result = 'failure'
        elif (called := Path(job.get('uses', '')).name) in ('agent-release.yml', 'docker.yml'):
            given = {key: self.evaluate(value, name) if str(value).startswith('${{') else value
                     for key, value in job['with'].items()}
            for key, value in load(called)['on']['workflow_call']['inputs'].items():
                assert not value.get('required') or key in given, f'{name} needs {key}'
                given.setdefault(key, value.get('default'))
            assert given.keys() == load(called)['on']['workflow_call']['inputs'].keys()
            inner = Run(called, self.version, self.event, given, project=self.project, registry=self.registry,
                        changed=self.changed, sees_all=self.sees_all, caller=self,
                        fails=[item.split('/', 1)[1] for item in self.fails if item.startswith(name + '/')],
                        before=[self.own[need] for need in self.ancestors(name)] + self.before)
            result = 'failure' if 'failure' in inner.results.values() else 'success'
            self.outputs[name] = {key: '' if value is None else value for key, value in inner.called_outputs.items()}
            self.results |= {f'{name}/{key}': value for key, value in inner.results.items()}
        else:
            result = 'success'
            for key, value in (job.get('outputs') or {}).items():
                value = self.evaluate(value, name)
                self.outputs[name][key] = str(value).lower() if isinstance(value, bool) else value or ''
        self.own[name] = self.results[name] = result


@lru_cache(None)
def release_kind(version, given):
    with tempfile.TemporaryDirectory() as directory:
        (Path(directory) / 'packaging').mkdir()
        (Path(directory) / 'packaging/version').write_text(version + '\n')
        source = Path(directory) / 'src/crates/nd-manager/src'
        source.mkdir(parents=True)
        (source / 'configuration.rs').write_text(f'const SOURCE: &str = "{REGISTRY}";\n')
        output = Path(directory) / 'output'
        subprocess.run([ROOT / '.github/scripts/release-kind.sh', *(f'{name}={value}' for name, value in given)],
                       cwd=directory, env=dict(os.environ, GITHUB_OUTPUT=str(output)), capture_output=True, check=True)
        return dict(line.split('=', 1) for line in output.read_text().splitlines())


# As release.yml starts them.
NIGHTLY = {'type': 'nightly', 'version': 'nightly', 'source_sha': '0' * 40, 'companion_run_id': '1'}
STABLE = {**NIGHTLY, 'type': 'release', 'version': '1.2.3'}
EVENTS = (('pull_request', None), ('push', None), ('workflow_dispatch', NIGHTLY), ('workflow_dispatch', STABLE))
OLD, NEW = 'v2.99.0', 'v3.0.0'
# Those that change something outside of the run.
PUBLISHES = {
    'build.yml': {'create-nightly', 'publish-nightly-artifacts', 'upload-release', 'publish-stable-artifacts',
                  'agent-release/publish', 'agent-release/packages', 'agent-release/channel'},
    'docker.yml': {'build-images-docker-hub', 'publish-docker-hub', 'build-images-quay', 'publish-quay',
                   'build-images-ghcr', 'publish-ghcr', 'trigger-subsequent-workflows'},
}
PUBLISHES['build.yml'] |= {f'docker/{job}' for job in PUBLISHES['docker.yml']}
STATIC = {'static-matrix', 'prepare-static-topology-ip-intel-stock', 'build-static', 'artifact-verification-static',
          'artifact-verification-updater'}
RELEASE = {'plan', 'stock', 'tree', 'combine', 'sign', 'finish', 'manager', 'try', 'image'}


class WorkflowJobsTest(unittest.TestCase):
    @staticmethod
    def each(workflow, version, event, inputs=None, **options):
        return [Run(workflow, version, event, inputs, sees_all=sees_all, **options) for sees_all in (True, False)]

    def test_release_starts_the_other_workflows_below_version_3_only(self):
        everything = {'trigger-artifacts', 'trigger-docker', 'trigger-packages', 'trigger-agent-release'}
        for version, started in ((OLD, everything), (NEW, {'trigger-artifacts'})):
            for event in ('schedule', 'workflow_dispatch'):
                for run in self.each('release.yml', version, event, NIGHTLY):
                    self.assertEqual({job for job in run.ran() if job.startswith('trigger-')}, started)

    def test_a_started_workflow_knows_all_its_inputs(self):
        """GitHub refuses the whole start if it does not."""
        for version in (OLD, NEW):
            for run in self.each('release.yml', version, 'workflow_dispatch', {**NIGHTLY, 'first_release': True}):
                for name in run.ran():
                    for step in run.jobs[name].get('steps', []):
                        if not step.get('uses', '').startswith('benc-uk/workflow-dispatch@'):
                            continue
                        given = json.loads(re.sub(r'\$\{\{(.*?)\}\}', lambda found: str(run.evaluate(found[1], name) or ''),
                                                  step['with']['inputs'], flags=re.S))
                        known = load(step['with']['workflow'])['on']['workflow_dispatch']['inputs']
                        self.assertLessEqual(given.keys(), known.keys(), f'{version} {name}')
                        for key, value in known.items():
                            self.assertTrue(not value.get('required') or key in given, f'{version} {name}: {key}')
                        self.assertEqual('first_release' in given, version == NEW, f'{version} {name}')

    def test_called_workflows_get_the_permissions_they_need(self):
        jobs = load('build.yml')['jobs']
        for caller in ('agent-release', 'docker'):
            called = load(f'{caller}.yml')
            for name, job in called['jobs'].items():
                permissions = dict(job.get('permissions') or called.get('permissions') or {})
                if any(step.get('with', {}).get('registry') == 'ghcr.io' for step in job.get('steps', [])):
                    permissions['packages'] = 'write'
                for scope, level in permissions.items():
                    given = jobs[caller]['permissions'].get(scope)
                    self.assertIn(given, ('write',) if level == 'write' else ('read', 'write'), f'{caller}/{name}')

    def test_every_image_from_version_3_on_is_made_from_the_release(self):
        steps = [step for job in load('docker.yml')['jobs'].values() for step in job.get('steps', [])
                 if step.get('uses', '').startswith('docker/build-push-action@')]
        self.assertGreater(len(steps), 3)
        for step in steps:
            self.assertIn("managed == 'true' && 'packaging/manager/docker/Dockerfile'", step['with']['file'])
            self.assertIn('steps.release.outputs.contexts', step['with']['build-contexts'])

    def test_builds_below_version_3_are_the_old_ones(self):
        for event, inputs in EVENTS:
            for run in self.each('build.yml', OLD, event, inputs):
                self.assertLessEqual(STATIC | {'build-dist', 'windows-build', 'prepare-upload'}, run.ran(), run)
                self.assertFalse({'agent-release', 'docker', 'artifact-verification-archive'} & run.ran(), run)
                self.assertEqual(run.ran() & PUBLISHES['build.yml'], self.downloads(inputs))

    def test_builds_from_version_3_on_have_the_release(self):
        for event, inputs in EVENTS:
            for run in self.each('build.yml', NEW, event, inputs):
                self.assertFalse(STATIC & run.ran(), run)
                self.assertLessEqual({f'agent-release/{job}' for job in RELEASE}, run.ran(), run)
                self.assertLessEqual({'prepare-upload', 'artifact-verification-dist', 'artifact-verification-archive'},
                                     run.ran(), run)
                published = run.ran() & PUBLISHES['build.yml']
                self.assertEqual(published, inputs and {job for job in PUBLISHES['build.yml'] if '/' in job}
                                 | self.downloads(inputs) or set())
                self.assertNotIn('failure', run.results.values())

    @staticmethod
    def downloads(inputs):
        return {None: set(), 'nightly': {'create-nightly', 'publish-nightly-artifacts'},
                'release': {'upload-release', 'publish-stable-artifacts'}}[inputs and inputs['type']]

    def test_a_pull_request_without_sources_builds_no_release(self):
        for version in (OLD, NEW):
            for run in self.each('build.yml', version, 'pull_request', changed=False):
                self.assertFalse({'agent-release', 'prepare-upload', 'static-matrix', 'docker'} & run.ran(), run)
        # A push goes on, with jobs that do nothing.
        for run in self.each('build.yml', NEW, 'push', changed=False):
            self.assertFalse({'agent-release', 'artifact-verification-archive', 'docker'} & run.ran(), run)
            self.assertIn('prepare-upload', run.ran(), run)

    def test_another_repository_publishes_nothing(self):
        for version in (OLD, NEW):
            for run in self.each('build.yml', version, 'workflow_dispatch', NIGHTLY, project='somebody/netdata'):
                self.assertFalse(PUBLISHES['build.yml'] & run.ran(), run)

    def test_nothing_is_published_after_a_failure(self):
        """A job that publishes does not run if anything that it builds on has failed."""
        for version, inputs in ((OLD, NIGHTLY), (OLD, STABLE), (NEW, NIGHTLY), (NEW, STABLE)):
            for good in self.each('build.yml', version, 'workflow_dispatch', inputs):
                for job in sorted(good.ran()):
                    run = Run('build.yml', version, 'workflow_dispatch', inputs, sees_all=good.sees_all, fails=[job])
                    outer = job.split('/')[0]
                    self.assertEqual(run.results[outer], 'failure')
                    for other in PUBLISHES['build.yml'] & run.ran() - {job}:
                        caller, _, inner = other.rpartition('/')
                        before = run.ancestors(caller or inner)
                        self.assertNotIn(outer, before, f'{other} ran after {job} failed')
                        if caller == outer:
                            called = load(f'{caller}.yml')['jobs']
                            self.assertNotIn(job.split('/')[1], ancestors(called, inner),
                                             f'{other} ran after {job} failed')

    def test_the_downloads_wait_for_the_release_and_its_test(self):
        jobs = load('build.yml')['jobs']
        for job in ('create-nightly', 'publish-nightly-artifacts', 'upload-release', 'publish-stable-artifacts'):
            self.assertLessEqual({'agent-release', 'artifact-verification-archive'}, ancestors(jobs, job))
        self.assertIn('agent-release', ancestors(jobs, 'docker'))
        # What was published can not be missing in the downloads without somebody seeing it.
        step = jobs['prepare-upload']['steps'][0]
        self.assertIn("needs.agent-release.outputs.digest == ''", step['if'])
        self.assertIn('exit 1', step['run'])

    def test_packages_and_images_of_before_end_with_version_2(self):
        for event, inputs in (('pull_request', None), ('push', None), ('workflow_dispatch', NIGHTLY)):
            for workflow in ('packaging.yml', 'docker.yml'):
                for run in self.each(workflow, NEW, event, inputs):
                    self.assertEqual(run.ran(), {'kind'}, run)
            for run in self.each('packaging.yml', OLD, event, inputs):
                self.assertIn('build', run.ran(), run)
            for run in self.each('docker.yml', OLD, event, inputs):
                self.assertLessEqual({'prepare-dem-stock', 'build-images'}, run.ran(), run)
                self.assertEqual(run.ran() & PUBLISHES['docker.yml'], PUBLISHES['docker.yml'] if inputs else set())

    def test_agent_release_by_itself_is_a_trial(self):
        for version in (OLD, NEW):
            for event, scripts in (('pull_request', {'scripts'}), ('workflow_dispatch', set())):
                for run in self.each('agent-release.yml', version, event, NIGHTLY if not scripts else None):
                    self.assertEqual(run.ran(), RELEASE | scripts, run)


def ancestors(jobs, name):
    needs = jobs[name].get('needs', [])
    needs = [needs] if isinstance(needs, str) else needs
    return set(needs).union(*(ancestors(jobs, need) for need in needs))


if __name__ == '__main__':
    unittest.main()
