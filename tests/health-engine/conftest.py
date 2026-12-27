# SPDX-License-Identifier: GPL-3.0-or-later
"""Options of the health engine tests, and the fixture that plays a scenario."""

import os
from pathlib import Path

import pytest

import scenario


def pytest_configure(config):
    config.addinivalue_line("markers", "reference: needs a --reference, and tests nothing without one")
    config.addinivalue_line("markers", "rules: needs an Agent with alerts.d, which one without PromQL does not have")


def pytest_addoption(parser):
    parser.addoption("--agent", default=os.environ.get("HEALTH_ENGINE_AGENT"),
                     help="a netdata binary built with unit tests and NETDATA_INTERNAL_CHECKS")
    parser.addoption("--reference", default=os.environ.get("HEALTH_ENGINE_REFERENCE"),
                     help="a netdata binary with the C engine, which every scenario is compared with")
    parser.addoption("--health-check", default=os.environ.get("HEALTH_CHECK"),
                     help="the helper program of src/crates/health-engine, built with the feature 'fixtures'. "
                          "It gets every trace, for the Rust engine alone")
    parser.addoption("--alert-replay", default=os.environ.get("ALERT_REPLAY"),
                     help="the helper program of src/crates/alert-rules, to compare the rules of alerts.d with")
    parser.addoption("--count", type=int, default=20000, help="how many random inputs C and Rust are compared on")
    parser.addoption("--seed", type=int, default=1, help="another number gives other random inputs")
    parser.addoption("--update", action="store_true", help="store the traces of this run as the expected ones")


@pytest.fixture
def play(request, tmp_path):
    """Plays a scenario on the Agent. A --reference has to give the same trace, and so does a --health-check, which has no Agent."""
    agent, reference = (request.config.getoption(name) for name in ("--agent", "--reference"))
    if not agent:
        pytest.skip("no --agent given")

    def run(steps, alerts, conf="", replay=True, place="", compare=True):
        """Runs of the same place find what the last one left there. Not to compare: Cloud's steps, for which each Agent makes its own ids."""
        steps, root = list(steps), tmp_path / place
        trace = scenario.play(Path(agent).resolve(), root / "rust", steps, alerts, conf)
        if reference and compare:
            c = scenario.play(Path(reference).resolve(), root / "c", steps, alerts, conf, engine="c")
            scenario.assert_same(c, trace)
        health_check = request.config.getoption("--health-check")
        if health_check and replay:
            scenario.compare(Path(health_check).resolve(), trace)
        return trace

    return run


@pytest.fixture
def play_on_reference(request, tmp_path):
    """Plays a scenario on the C engine alone, whose answers are then for the --health-check."""
    reference = request.config.getoption("--reference")
    if not reference:
        pytest.skip("no --reference given")

    def run(steps, alerts, conf=""):
        return scenario.play(Path(reference).resolve(), tmp_path / "c", steps, alerts, conf, engine="c")

    return run


@pytest.fixture
def health_check(request):
    program = request.config.getoption("--health-check")
    if not program:
        pytest.skip("no --health-check given")
    return Path(program).resolve()
