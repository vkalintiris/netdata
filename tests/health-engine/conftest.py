# SPDX-License-Identifier: GPL-3.0-or-later
"""Options of the health engine tests, and the fixture that plays a scenario."""

import os
from pathlib import Path

import pytest

import scenario


def pytest_addoption(parser):
    parser.addoption("--agent", default=os.environ.get("HEALTH_ENGINE_AGENT"),
                     help="a netdata binary built with unit tests and NETDATA_INTERNAL_CHECKS")
    parser.addoption("--health-check", default=os.environ.get("HEALTH_CHECK"),
                     help="the helper program of src/crates/health-engine, built with the feature 'fixtures'. "
                          "All tests then compare the Rust engine with the C engine")
    parser.addoption("--alert-replay", default=os.environ.get("ALERT_REPLAY"),
                     help="the helper program of src/crates/alert-rules, to compare the rules of alerts.d with")
    parser.addoption("--count", type=int, default=20000, help="how many random inputs C and Rust are compared on")
    parser.addoption("--seed", type=int, default=1, help="another number gives other random inputs")
    parser.addoption("--update", action="store_true", help="store the traces of this run as the expected ones")


@pytest.fixture
def play(request, tmp_path):
    """Plays a scenario on the C engine and compares the Rust engine with it: in the Agent, and alone if there is a --health-check."""
    agent = request.config.getoption("--agent")
    if not agent:
        pytest.skip("no --agent given")

    def run(steps, alerts, conf="", replay=True):
        steps = list(steps)
        trace = scenario.play(Path(agent).resolve(), tmp_path / "c", steps, alerts, conf)
        rust = scenario.play(Path(agent).resolve(), tmp_path / "rust", steps, alerts, conf, engine="rust")
        scenario.assert_same(trace, rust)
        health_check = request.config.getoption("--health-check")
        if health_check and replay:
            scenario.compare(Path(health_check).resolve(), trace)
        return trace

    return run


@pytest.fixture
def health_check(request):
    program = request.config.getoption("--health-check")
    if not program:
        pytest.skip("no --health-check given")
    return Path(program).resolve()
