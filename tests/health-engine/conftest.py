# SPDX-License-Identifier: GPL-3.0-or-later
"""Options of the health engine tests, and the fixture that plays a scenario."""

import os
from pathlib import Path

import pytest

import scenario


def pytest_addoption(parser):
    parser.addoption("--agent", default=os.environ.get("HEALTH_ENGINE_AGENT"),
                     help="a netdata binary built with unit tests and NETDATA_INTERNAL_CHECKS")
    parser.addoption("--update", action="store_true", help="store the traces of this run as the expected ones")


@pytest.fixture
def play(request, tmp_path):
    agent = request.config.getoption("--agent")
    if not agent:
        pytest.skip("no --agent given")

    def run(steps, alerts, conf=""):
        return scenario.play(Path(agent).resolve(), tmp_path, steps, alerts, conf)

    return run
