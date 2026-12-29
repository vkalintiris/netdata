# SPDX-License-Identifier: GPL-3.0-or-later
"""The engine decides today what it decided when the traces in scenarios/ were stored."""

import itertools
import shutil
from pathlib import Path

import pytest

SCENARIOS = sorted(p.parent for p in (Path(__file__).parent / "scenarios").glob("*/scenario.jsonl"))


@pytest.mark.parametrize("directory", SCENARIOS, ids=[d.name for d in SCENARIOS])
def test_trace_is_unchanged(play, request, directory):
    conf = directory / "netdata.conf"
    before = directory / "before.jsonl"  # the run that a restart continues
    for steps in [before, directory / "scenario.jsonl"] if before.exists() else [directory / "scenario.jsonl"]:
        trace = play(steps.read_text().splitlines(), {"alerts.conf": (directory / "alerts.conf").read_text(errors="surrogateescape")},
                     conf.read_text() if conf.exists() else "")
    stored = directory / "trace.jsonl"

    if request.config.getoption("--update"):
        shutil.copyfile(trace, stored)
        return

    with open(stored) as expected, open(trace) as actual:
        for number, (want, have) in enumerate(itertools.zip_longest(expected, actual), 1):
            assert have == want, f"first difference at line {number} of {stored}"
