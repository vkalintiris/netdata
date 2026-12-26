# SPDX-License-Identifier: GPL-3.0-or-later
"""How build.py selects and runs tools, the refused panic setting, and public functions without a user."""
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import pytest

import build
from build import scratch_root
import layout


class ToolSelection(unittest.TestCase):
    def setUp(self):
        self.task = build.directory(tempfile.mkdtemp(prefix="tool-path-", dir=scratch_root()))
        self.addCleanup(shutil.rmtree, self.task, True)
        # Compilers and rustup shims use their invocation name to select a mode.
        self.alias = self.task / "compiler-alias"
        self.alias.symlink_to(sys.executable)

    def test_empty_path_searches_caller_directory(self):
        self.addCleanup(os.chdir, os.getcwd())
        os.chdir(self.task)
        self.assertEqual(build.tool_path(self.alias.name, {"PATH": ""}), str(self.alias))

    def test_missing_path_uses_system_default(self):
        with patch.dict(os.environ, PATH=str(self.task)):
            with self.assertRaises(FileNotFoundError):
                build.tool_path(self.alias.name, {})

    def test_relative_path_selects_the_same_tool_after_changing_directory(self):
        child = self.task / "child"
        child.mkdir()
        env = dict(os.environ, PATH=os.path.relpath(self.task))
        build.run([self.alias.name, "--version"], child, env)


def test_panic_abort_does_not_compile(toolbox):
    """A panic must be caught before it reaches C, which needs panic=unwind; another setting must not build."""
    toolbox.need("cargo")
    # A target directory of its own neither needs nor disturbs another build.
    env = dict(os.environ, CARGO_TARGET_DIR=str(scratch_root("panic-abort-target")), CARGO_PROFILE_DEV_PANIC="abort")
    done = subprocess.run(["cargo", "check", "--locked", "--lib"], cwd=layout.LIBRARY_CRATE, env=env,
                          capture_output=True, text=True, timeout=1800)
    assert done.returncode != 0
    assert "requires panic=unwind" in done.stderr


EXAMPLE = "in_memory"  # the other user of the engine: a Rust program with a storage of its own


def archive_crates():
    """The crates of this repository whose code gets into the Agent's archive, as Rust names them in symbols.

    The crate of the archive itself has no code.
    """
    metadata = json.loads(subprocess.check_output(["cargo", "metadata", "--locked", "--format-version", "1"],
                                                  cwd=layout.LIBRARY_CRATE, stderr=subprocess.DEVNULL, timeout=600))
    packages = {package["id"]: package for package in metadata["packages"]}
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    archive = next(name for name, package in packages.items()
                   if Path(package["manifest_path"]).parent == layout.LIBRARY_CRATE)
    waiting = [archive]
    found = set()
    while waiting:
        crate = waiting.pop()
        if crate not in found and packages[crate]["source"] is None:
            found.add(crate)
            # The kind is null for a normal dependency, and "dev" or "build" for the others.
            waiting += [dependency["pkg"] for dependency in nodes[crate]["deps"]
                        if any(kind["kind"] is None for kind in dependency["dep_kinds"])]
    return {packages[crate]["name"].replace("-", "_") for crate in found - {archive}}


def exported_functions(archive):
    """The functions that the crates export for the Agent's C code. Their names are not mangled."""
    lines = subprocess.run(["nm", "--defined-only", archive], capture_output=True, text=True, timeout=600).stdout
    return set(re.findall(r"^[0-9a-f]+ T (netdata_\w+)$", lines, re.MULTILINE))


def called_in_c():
    """The names like those of `exported_functions` that the Agent's C and C++ code calls, without its tests."""
    source = layout.REPOSITORY / "src"
    called = set()
    for path in source.rglob("*"):
        if path.suffix in (".c", ".cc", ".h") and path.is_file() and not path.stem.endswith("test") \
                and path.relative_to(source).parts[0] not in ("crates", "go"):
            called.update(re.findall(r"\b(netdata_\w+)\s*\(", path.read_text(encoding="utf-8", errors="replace")))
    return called


def functions(program, crates):
    """The functions of `crates` that `program` defines, except closures, generic ones and those of a trait.

    The names are demangled: the copy of an inline function in another crate has a symbol of its own.
    """
    lines = subprocess.run(["nm", "--defined-only", program], capture_output=True, text=True, timeout=600).stdout
    # Rust's v0 names: N is a path and v a value; then M for an inherent impl, the modules, and C for the crate.
    names = "|".join(f"{len(crate)}{crate}" for crate in crates)
    pattern = re.compile(rf"_RNv(?:M(?:s[0-9A-Za-z]*_)?)?(?:N[a-z])*C(?:s[0-9A-Za-z]*_)?({names})")
    found = {crate: set() for crate in crates}
    for line in lines.splitlines():
        kind, _, name = line.partition(" ")[2].partition(" ")
        match = pattern.match(name) if kind in ("t", "T") else None
        if match:
            found[match[1].lstrip("0123456789")].add(name)
    return {crate: set(demangled(names)) for crate, names in found.items()}


def demangled(names):
    done = subprocess.run(["c++filt"], input="\n".join(names), capture_output=True, text=True, timeout=60, check=True)
    return done.stdout.splitlines()


# Public functions whose first user is another crate that is not there yet: the one that evaluates alert rules.
AWAITED = {"<netdata_promql::agent::store::Data>::new"}


@pytest.mark.skipif(sys.platform != "linux", reason="the flags are those of the linkers on Linux")
def test_every_public_function_has_a_user(toolbox, tmp_path):
    """The compiler reports unused code only inside a crate. Here the linker drops what neither the Agent's C code nor
    EXAMPLE reaches.

    The build has no features, as in a packaged Agent, so it also fails on code that only tests or helper programs use.
    What it cannot see: generic and inlined functions, methods of traits, types and constants.
    """
    toolbox.need("cargo")
    target = scratch_root("unused-target")
    # Without optimisation no function is inlined, and so missing from the archive.
    env = dict(os.environ, CARGO_PROFILE_DEV_OPT_LEVEL="0", RUSTFLAGS="-Csymbol-mangling-version=v0")
    build.run(["cargo", "build", "--locked", "--target-dir", target], layout.LIBRARY_CRATE, env)
    archive = target / "debug/libnetdata_rust.a"
    exported = exported_functions(archive)
    assert exported, "the archive exports nothing for the Agent"
    uncalled = sorted(exported - called_in_c())
    assert not uncalled, "exported functions that no C code calls, except perhaps a test:\n" + "\n".join(uncalled)
    script, linked = tmp_path / "exported", tmp_path / "linked.so"
    script.write_text(f"{{ global: {'; '.join(sorted(exported))}; local: *; }};\n")
    build.run(["cc", "-shared", f"-Wl,--gc-sections,--version-script={script},--unresolved-symbols=ignore-all",
               *(f"-Wl,-u,{entry}" for entry in sorted(exported)), archive, "-o", linked], layout.LIBRARY_CRATE, env)

    # With both packages, the crates below have the same features as in the archive, and so the names are the same.
    build.run(["cargo", "build", "--locked", "-p", "netdata-rust", "-p", "netdata-promql-engine",
               "--example", EXAMPLE, "--target-dir", target], layout.CRATE, env)

    crates = archive_crates()
    every, used = functions(archive, crates), functions(linked, crates)
    for crate, names in functions(target / "debug/examples" / EXAMPLE, crates).items():
        used[crate] |= names
    # The names have a hash of the crate, which changes.
    unused = sorted(re.sub(r"\[[0-9a-f]+\]", "", name) for crate in crates for name in every[crate] - used[crate])
    surplus = sorted(set(unused) - AWAITED)
    assert not surplus, "public functions without a user:\n" + "\n".join(surplus)
    arrived = sorted(AWAITED - set(unused))
    assert not arrived, "these have a user now, take them out of AWAITED:\n" + "\n".join(arrived)
    idle = sorted(crate for crate in crates if not every[crate])
    assert not idle, "crates that the archive depends on, but does not use"
