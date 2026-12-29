# SPDX-License-Identifier: GPL-3.0-or-later
"""The small tests that are inside the Agent."""

import os
import subprocess

import pytest


@pytest.mark.parametrize("name", ["rustagenttest", "healthconfigtest", "alertqueuetest"])
def test_inside_the_agent(pytestconfig, tmp_path, name):
    agent = pytestconfig.getoption("--agent")
    if not agent:
        pytest.skip("no --agent given")
    for directory in ("etc", "lib/registry", "cache", "log", "run", "tmp"):
        (tmp_path / directory).mkdir(parents=True)
    places = {"config": "etc", "stock config": "etc", "lib": "lib", "cache": "cache", "log": "log", "registry": "lib/registry"}
    conf = tmp_path / "netdata.conf"
    conf.write_text("[directories]\n" + "".join(f"    {place} = {tmp_path / directory}\n" for place, directory in places.items()))
    env = {**os.environ, "NETDATA_RUN_DIR": str(tmp_path / "run"), "TMPDIR": str(tmp_path / "tmp")}
    ran = subprocess.run([os.path.abspath(agent), "-c", str(conf), "-W", name], cwd=tmp_path, env=env, capture_output=True, text=True, timeout=300)
    assert ran.returncode == 0, ran.stdout[-5000:] + ran.stderr[-5000:]
