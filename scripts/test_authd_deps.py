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


def load_gate():
    spec = importlib.util.spec_from_file_location("authd_deps", GATE)
    gate = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(gate)
    return gate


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
        if source and (len(entry) == 4 or name not in ("skorupa-lock", "shell")):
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
            self.assertIn(f"links {crate}", result.stderr)

    def test_req_auth_010_other_packages_do_not_count(self):
        result = self.run_gate(lock(("skorupa-lock", ("rustix",)), ("rustix", ()), ("shell", ("zbus",))))
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_req_auth_010_deny_rules_match_by_name_and_prefix(self):
        gate = load_gate()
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

    def test_req_auth_010_the_reviewed_git_crate_must_resolve_to_the_reviewed_commit(self):
        gate = load_gate()
        rev = gate.PAM_REV
        for resolved, code in ((rev, 0), ("0" * 40, 1)):
            fork = f"git+https://github.com/scrappyworks/rust-pam-client?rev={rev}#{resolved}"
            result = self.run_gate(
                lock(("skorupa-lock", ("pam-client2",)), ("pam-client2", "1.0.0", fork, ()))
            )
            self.assertEqual(result.returncode, code, result.stderr)

    def test_req_auth_010_a_registry_crate_named_like_the_root_is_not_exempt(self):
        result = self.run_gate(
            lock(("skorupa-lock", ("rustix", "skorupa-lock 2.0.0")), ("rustix", ()), ("skorupa-lock", "2.0.0", REGISTRY, ()))
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("unreviewed skorupa-lock", result.stderr)

    def test_req_auth_010_path_crates_and_source_replacement_are_checked(self):
        gate = load_gate()
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for name, crate in (("protocol", "skorupa-protocol"), ("lock", "skorupa-lock")):
                (root / name).mkdir()
                (root / name / "Cargo.toml").write_text(f'[package]\nname = "{crate}"\n')
            self.assertEqual(gate.source_problems(root), [])
            (root / "other").mkdir()
            (root / "other" / "Cargo.toml").write_text('[package]\nname = "skorupa-protocol"\n')
            self.assertTrue(gate.source_problems(root))
            (root / "other" / "Cargo.toml").write_text('[patch.crates-io]\nzeroize = { path = "x" }\n')
            self.assertTrue(gate.source_problems(root))
            (root / "other" / "Cargo.toml").unlink()
            (root / ".cargo").mkdir()
            (root / ".cargo" / "config.toml").write_text('[source.crates-io]\nreplace-with = "mirror"\n')
            self.assertTrue(gate.source_problems(root))
            (root / ".cargo" / "config.toml").unlink()
            (root / "protocol" / "Cargo.toml").write_text('[package]\nname = "impostor"\n')
            self.assertTrue(gate.source_problems(root))

    def test_req_auth_010_a_replaced_package_fails(self):
        text = lock(("skorupa-lock", ("rustix",)), ("rustix", ()))
        text += '[[package]]\nname = "libc"\nversion = "1.0.0"\nreplace = "x 1.0.0"\n'
        result = self.run_gate(text.replace('dependencies = ["rustix"]', 'dependencies = ["rustix", "libc"]'))
        self.assertEqual(result.returncode, 1)
        self.assertIn("is replaced", result.stderr)

    def test_req_auth_010_a_path_edge_without_a_source_means_the_path_package(self):
        result = self.run_gate(
            lock(
                ("skorupa-lock", ("rustix 1.0.0",)),
                ("rustix", "1.0.0", None, ()),
                ("rustix", "1.0.0", REGISTRY, ("zbus",)),
                ("zbus", ()),
            )
        )
        self.assertNotIn("does not name", result.stderr)
        self.assertNotIn("zbus", result.stderr)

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
        # The git crate is not reviewed here, but the edge must resolve to it.
        self.assertNotIn("does not name", result.stderr)
        # The git package was selected, not the registry one that links zbus.
        self.assertEqual(result.returncode, 1)
        self.assertNotIn("zbus", result.stderr)
        self.assertIn("unreviewed rustix", result.stderr)

    def test_req_auth_010_the_repository_lock_file_passes(self):
        result = subprocess.run(
            [sys.executable, "-B", GATE, "--lockfile", ROOT / "Cargo.lock", "--root", ROOT],
            capture_output=True,
            text=True,
        )
        self.assertEqual(result.returncode, 0, result.stderr)


if __name__ == "__main__":
    unittest.main()
