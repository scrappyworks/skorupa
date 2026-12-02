#!/usr/bin/env python3
"""Tests of dep-gate.py on small synthetic graphs."""

import importlib.util
import unittest
from pathlib import Path

spec = importlib.util.spec_from_file_location("dep_gate", Path(__file__).with_name("dep-gate.py"))
dep_gate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(dep_gate)


def graph(edges: dict[str, list[tuple[str, str | None]]], members: list[str]) -> dict:
    names = set(edges) | {d for deps in edges.values() for d, _ in deps}
    return {
        "packages": [{"id": n, "name": n} for n in names],
        "workspace_members": members,
        "resolve": {
            "nodes": [
                {
                    "id": n,
                    "deps": [{"pkg": d, "dep_kinds": [{"kind": k}]} for d, k in edges.get(n, [])],
                }
                for n in names
            ]
        },
    }


class DepGate(unittest.TestCase):
    def test_the_allowed_crate_may_reach_zbus_even_through_others(self):
        g = graph({"skorupa-bridge": [("mid", None)], "mid": [("zbus", None)]}, ["skorupa-bridge"])
        self.assertEqual(dep_gate.offenders(g), [])

    def test_a_direct_dependency_of_another_member_fails(self):
        g = graph({"skorupa-lock": [("zbus", None)]}, ["skorupa-lock"])
        self.assertEqual(dep_gate.offenders(g), ["skorupa-lock -> zbus"])

    def test_a_dependency_through_the_allowed_crate_fails(self):
        g = graph(
            {"skorupa-lock": [("skorupa-bridge", None)], "skorupa-bridge": [("zbus", None)]},
            ["skorupa-lock", "skorupa-bridge"],
        )
        self.assertEqual(dep_gate.offenders(g), ["skorupa-lock -> skorupa-bridge -> zbus"])

    def test_build_dependencies_count_and_dev_dependencies_do_not(self):
        build = graph({"skorupa-lock": [("zbus", "build")]}, ["skorupa-lock"])
        self.assertEqual(len(dep_gate.offenders(build)), 1)
        dev = graph({"skorupa-lock": [("zbus", "dev")]}, ["skorupa-lock"])
        self.assertEqual(dep_gate.offenders(dev), [])


if __name__ == "__main__":
    unittest.main()
