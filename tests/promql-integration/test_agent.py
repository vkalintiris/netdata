# SPDX-License-Identifier: GPL-3.0-or-later
"""The Agent's own test entries, started from the Agent binary that --promql-agent names.

test_storage runs the storage fixture (-W promql-dbengine-storage) one phase and codec at a time. The phases of a
codec run in their order and each runs once: a test that selects a later phase alone runs the earlier ones first.
When a phase fails, the later phases of its codec that need it fail too, with a message that names it.
test_live starts the HTTP fixture (-W promql-http-fixture) once per codec, and once in each database mode without
pages, and sends it real HTTP requests.
test_streaming starts two Agents without a test entry, a parent and its child.
"""
import pytest

from conftest import together
import live
import storage
import streaming

PROMQL_NEEDS = ("agent",)
# The storage phases of each codec in this process, by codec.
STORAGE = {}


def pytest_generate_tests(metafunc):
    codecs = metafunc.config.promql_codecs
    if metafunc.function.__name__ == "test_storage":
        metafunc.parametrize(("codec", "phase"), [
            pytest.param(codec, phase, id=f"{codec}-{phase}", marks=together(f"storage-{codec}"))
            for codec in codecs for phase in storage.PHASES])
    elif "codec" in metafunc.fixturenames:
        metafunc.parametrize("codec", [*codecs, *live.MODES])


def test_storage(toolbox, request, codec, phase):
    binary = toolbox.find("agent")["binary"]
    if codec not in STORAGE:
        directory = toolbox.scratch(f"storage-{codec}")
        STORAGE[codec] = toolbox.check(request.node, lambda: storage.Storage(binary, directory, codec),
                                       evidence=directory)
    phases = STORAGE[codec]
    toolbox.check(request.node, lambda: phases.run(phase), evidence=phases.directory)


def test_live(toolbox, request, codec):
    binary = toolbox.find("agent")["binary"]
    directory, runtime = toolbox.scratch("live"), toolbox.agent_runtime()
    toolbox.check(request.node, lambda: live.check(binary, codec, directory, runtime), evidence=directory)


def test_streaming(toolbox, request):
    binary = toolbox.find("agent")["binary"]
    directory, runtimes = toolbox.scratch("streaming"), [toolbox.agent_runtime() for _ in range(2)]
    toolbox.check(request.node, lambda: streaming.check(binary, directory, runtimes), evidence=directory)
