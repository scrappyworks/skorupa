"""Tests for the REQ-AUTH-010 dependency gate."""

import importlib.util
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

GATE = Path(__file__).with_name("authd-deps.py").resolve()
ROOT = Path(__file__).resolve().parent.parent
REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"


def lock(*packages: tuple) -> str:
    """Lock entries as (name, deps), (name, version, deps) or (name, version, source, deps)."""
    text = ""
    for entry in packages:
        name, version, source, deps = {
            2: lambda e: (e[0], "1.0.0", REGISTRY, e[1]),
            3: lambda e: (e[0], e[1], REGISTRY, e[2]),
            4: lambda e: e,
        }[len(entry)](entry)
        text += f'[[package]]\nname = "{name}"\nversion = "{version}"\n'
        if source and name not in ("skorupa-lock", "shell"):
            text += f'source = "{source}"\n'
        text += f'dependencies = {list(deps)!r}\n\n'.replace("'", '"')
    return text


class AuthdDependencyTests(unittest.TestCase):
    def run_gate(self, text: str):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "Cargo.lock"
            path.write_text(text)
            return subprocess.run(
                [sys.executable, "-B", GATE, "--lockfile", path], capture_output=True, text=True
            )

    def test_req_auth_010_a_transitive_dbus_crate_fails(self):
        result = self.run_gate(
            lock(("skorupa-lock", ("helper",)), ("helper", ("zbus 1.0.0",)), ("zbus", ()))
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("links zbus", result.stderr)

    def test_req_auth_010_network_and_gui_crates_fail_by_prefix(self):
        for crate in ("tokio", "hyper", "wayland-client", "dbus-codegen"):
            result = self.run_gate(lock(("skorupa-lock", (crate,)), (crate, ())))
            self.assertEqual(result.returncode, 1, crate)

    def test_req_auth_010_other_packages_do_not_count(self):
        result = self.run_gate(lock(("skorupa-lock", ("rustix",)), ("rustix", ()), ("shell", ("zbus",))))
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_req_auth_010_deny_rules_match_by_name_and_prefix(self):
        spec = importlib.util.spec_from_file_location("authd_deps", GATE)
        gate = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(gate)
        for name in ("zbus", "dbus-codegen", "tokio", "hyper", "wayland-client", "smithay"):
            self.assertTrue(gate.forbidden(name), name)
        for name in ("rustix", "dbusfoo-not", "zeroize"):
            self.assertFalse(gate.forbidden(name), name)

    def test_req_auth_010_a_crate_from_another_source_is_unreviewed(self):
        git = "git+https://example.invalid/rustix"
        result = self.run_gate(lock(("skorupa-lock", ("rustix",)), ("rustix", "1.0.0", git, ())))
        self.assertEqual(result.returncode, 1)
        self.assertIn("unreviewed rustix", result.stderr)

    def test_req_auth_010_same_name_and_version_from_two_sources_stay_apart(self):
        registry, git = REGISTRY, "git+https://example.invalid/r"
        result = self.run_gate(
            lock(
                ("skorupa-lock", (f"rustix 1.0.0 ({REGISTRY})",)),
                ("rustix", "1.0.0", registry, ("libc",)),
                ("rustix", "1.0.0", git, ("zbus",)),
                ("libc", ()),
                ("zbus", ()),
            )
        )
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_req_auth_010_a_dev_dependency_cycle_to_the_root_is_not_unreviewed(self):
        result = self.run_gate(
            lock(
                ("skorupa-lock", ("skorupa-protocol",)),
                ("skorupa-protocol", "1.0.0", None, ("skorupa-lock",)),
            )
        )
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_req_auth_010_a_git_crate_at_another_revision_is_unreviewed(self):
        fork = "git+https://github.com/scrappyworks/rust-pam-client?rev=0000#0000"
        result = self.run_gate(
            lock(("skorupa-lock", ("pam-client2",)), ("pam-client2", "1.0.0", fork, ()))
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("unreviewed pam-client2", result.stderr)

    def test_req_auth_010_an_unreviewed_crate_fails(self):
        result = self.run_gate(lock(("skorupa-lock", ("sdl2",)), ("sdl2", ())))
        self.assertEqual(result.returncode, 1)
        self.assertIn("unreviewed sdl2", result.stderr)

    def test_req_auth_010_two_versions_keep_their_own_dependencies(self):
        result = self.run_gate(
            lock(
                ("skorupa-lock", ("rustix 1.0.0",)),
                ("rustix", "1.0.0", ("libc",)),
                ("rustix", "2.0.0", ("zbus",)),
                ("libc", ()),
                ("zbus", ()),
            )
        )
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_req_auth_010_a_git_source_matches_without_its_commit(self):
        git = "git+https://example.invalid/r?rev=abc"
        result = self.run_gate(
            lock(
                ("skorupa-lock", (f"rustix 1.0.0 ({git})",)),
                ("rustix", "1.0.0", REGISTRY, ("zbus",)),
                ("rustix", "1.0.0", f"{git}#def", ("libc",)),
                ("libc", ()),
                ("zbus", ()),
            )
        )
        # The git crate is not reviewed here, but the edge must resolve.
        self.assertNotIn("does not name", result.stderr)

    def test_req_auth_010_the_repository_lock_file_passes(self):
        result = subprocess.run(
            [sys.executable, "-B", GATE, "--lockfile", ROOT / "Cargo.lock"],
            capture_output=True,
            text=True,
        )
        self.assertEqual(result.returncode, 0, result.stderr)


if __name__ == "__main__":
    unittest.main()
