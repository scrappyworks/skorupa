#!/usr/bin/env python3
"""Fail when a workspace crate other than an allowed one reaches a gated crate.

cargo-deny's `wrappers` only name the direct dependents of a banned crate, so a
crate that depends on an allowed one would pass. This walks the resolved normal
and build dependencies (not dev dependencies) of every workspace member, with all
features on so that an optional edge counts, and
fails on any path to a gated crate from a member that is not allowed to reach
it (REQ-DEP-011: zbus only in the lock bridge and the shell).

    dep-gate.py MANIFEST...
"""

import json
import subprocess
import sys

# crate -> workspace members that may reach it, directly or not
GATES = {"zbus": {"skorupa-bridge", "skorupa-shell"}}


def offenders(metadata: dict, gates: dict[str, set[str]] = GATES) -> list[str]:
    """Paths "member -> ... -> gated crate" that the policy does not allow."""
    packages = {p["id"]: p["name"] for p in metadata["packages"]}
    members = set(metadata["workspace_members"])
    edges = {}
    for node in metadata["resolve"]["nodes"]:
        edges[node["id"]] = [
            d["pkg"]
            for d in node["deps"]
            if any(k["kind"] in (None, "build") for k in d["dep_kinds"])
        ]
    found = []
    for member in sorted(members, key=lambda m: packages[m]):
        name = packages[member]
        stack, seen = [(member, [name])], {member}
        while stack:
            node, path = stack.pop()
            for child in edges.get(node, []):
                if child in seen:
                    continue
                seen.add(child)
                child_name = packages[child]
                if child_name in gates and name not in gates[child_name]:
                    found.append(" -> ".join([*path, child_name]))
                stack.append((child, [*path, child_name]))
    return found


def main(manifests: list[str]) -> int:
    failed = []
    for manifest in manifests:
        out = subprocess.run(
            [
                "cargo",
                "metadata",
                "--locked",
                "--all-features",
                "--format-version",
                "1",
                "--manifest-path",
                manifest,
            ],
            check=True,
            stdout=subprocess.PIPE,
            text=True,
        ).stdout
        failed += [f"{manifest}: {path}" for path in offenders(json.loads(out))]
    for line in failed:
        print(f"dep-gate: {line}", file=sys.stderr)
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:] or ["Cargo.toml", "compositor/Cargo.toml", "fuzz/Cargo.toml"]))
