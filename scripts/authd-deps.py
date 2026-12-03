#!/usr/bin/env python3
"""Check that `authd` links no D-Bus, network or GUI crate (REQ-AUTH-010).

`skorupa-authd` is a binary of the `skorupa-lock` package, and Cargo records
dependencies per package, so the check covers every crate reachable from that
package in Cargo.lock, including development dependencies. A D-Bus bridge or
a UI belongs in another package.

A crate on the deny list is refused by name. Any other crate that is not on
the allow list is refused until someone has reviewed it and added it there.

    authd-deps.py [--lockfile Cargo.lock] [--package skorupa-lock] [--root .]
"""

import argparse
import sys
import tomllib
from pathlib import Path

# A crate is refused when its name equals an entry or starts with one that ends in "-".
FORBIDDEN = (
    # D-Bus.
    "zbus", "zvariant", "dbus", "dbus-", "libdbus-sys", "sd-bus", "sdbus",
    # Network and async runtimes that bring sockets beyond AF_UNIX.
    "tokio", "mio", "hyper", "h2", "reqwest", "ureq", "curl", "rustls", "openssl",
    "native-tls", "socket2", "async-std", "async-io", "smol", "quinn", "hickory-",
    # GUI, rendering and display servers.
    "smithay", "wayland-", "winit", "slint", "slint-", "gtk", "gtk4", "iced", "egui",
    "glib", "cairo-rs", "pango", "xcb", "x11", "x11rb", "drm", "gbm", "wgpu", "skia-safe",
)


# Reviewed crates and the exact origin each may come from; the origin of a git
# crate includes its pinned revision and the commit the lock resolved it to. Adding a crate, or moving one to another
# origin or revision, is a decision about what `authd` links. `None` is a path
# crate of this workspace.
CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"
PAM_REV = "6825c34e29c14aaa5b4ef5267d05b49c577e8d7b"
PAM_FORK = f"git+https://github.com/scrappyworks/rust-pam-client?rev={PAM_REV}#{PAM_REV}"
ALLOWED = {
    CRATES_IO: frozenset((
        "autocfg", "bitflags", "cfg-if", "chacha20", "core_detect", "cpufeatures", "errno",
        "getrandom", "libc", "linux-raw-sys", "num-traits", "pam-sys2", "proptest", "r-efi",
        "rand", "rand_core", "rand_xorshift", "regex-syntax", "rustix", "rustversion",
        "unarray", "windows-link", "windows-sys", "zeroize",
    )),
    PAM_FORK: frozenset(("pam-client2",)),
    None: frozenset(("skorupa-protocol",)),
}


def forbidden(name: str) -> bool:
    return any(name == entry or (entry.endswith("-") and name.startswith(entry)) for entry in FORBIDDEN)


def reachable(lock: dict, package: str) -> set[tuple[str, str | None]]:
    """The (name, origin) of every crate that `package` depends on.

    Edges follow the exact package a lock entry names: name, version and
    source, so two crates that share a name keep their own dependencies.
    """
    entries = {}
    for entry in lock.get("package", []):
        # Cargo records a replaced package with `replace` instead of its own
        # dependencies and resolves through the replacement: not reviewable here.
        if "replace" in entry:
            raise SystemExit(f"authd-deps: {entry['name']} is replaced in the lock file")
        entries[(entry["name"], entry["version"], entry.get("source"))] = entry
    # Only the workspace package (a path crate has no source) is the root; a
    # registry or git crate of the same name is an ordinary dependency.
    roots = [key for key in entries if key[0] == package and key[2] is None]
    if len(roots) != 1:
        raise SystemExit(f"authd-deps: package {package} must be in the lock file once, as a path crate")

    def resolve(spec: str) -> tuple[str, str, str | None]:
        # "name", "name version" or "name version (source)".
        name, *rest = spec.split(" ", 2)
        version = rest[0] if rest else None
        source = rest[1].strip("()") if len(rest) > 1 else None
        found = [
            key for key in entries
            if key[0] == name
            and (version is None or key[1] == version)
            # A git source ends with the resolved commit only in the package entry.
            and (source is None or (key[2] or "").split("#")[0] == source.split("#")[0])
        ]
        # Without a source, Cargo means the path package if one has the name and version.
        if len(found) > 1 and source is None:
            found = [key for key in found if key[2] is None] or found
        if len(found) != 1:
            raise SystemExit(f"authd-deps: {spec} does not name one package")
        return found[0]

    seen: set[tuple[str, str, str | None]] = set()
    pending = list(roots)
    while pending:
        for spec in entries[pending.pop()].get("dependencies", []):
            key = resolve(spec)
            if key not in seen:
                seen.add(key)
                pending.append(key)
    # A dev-dependency cycle can lead back to the package itself.
    return {(name, source) for name, _, source in seen - set(roots)}


# Where each path crate of this workspace must live, relative to the root.
PATH_CRATES = {"skorupa-protocol": "protocol", "skorupa-lock": "lock"}


def manifest_name(path: Path) -> str | None:
    try:
        return tomllib.loads(path.read_text()).get("package", {}).get("name")
    except (OSError, tomllib.TOMLDecodeError):
        return None


def source_problems(root: Path) -> list[str]:
    """What the lock file cannot show: where path crates live and whether Cargo
    may fetch a crate from somewhere other than the source the lock records."""
    problems = []
    for name, directory in PATH_CRATES.items():
        if manifest_name(root / directory / "Cargo.toml") != name:
            problems.append(f"{name} must be the crate in {directory}/")
    for path in sorted(root.rglob("*.toml")):
        relative = path.relative_to(root)
        if "target" in relative.parts or ".git" in relative.parts:
            continue
        if path.name == "Cargo.toml" and relative.parts[0] != "protocol":
            if manifest_name(path) == "skorupa-protocol":
                problems.append(f"{relative} also names itself skorupa-protocol")
        if path.name == "Cargo.toml" or path.parent.name == ".cargo":
            try:
                document = tomllib.loads(path.read_text())
            except tomllib.TOMLDecodeError:
                problems.append(f"{relative} does not parse")
                continue
            sections = ("patch", "replace", "source")
            if path.name == "Cargo.toml":
                sections = ("patch", "replace")
            for section in sections:
                if section in document:
                    problems.append(f"{relative} has [{section}], which can replace a reviewed crate")
    return problems


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--lockfile", type=Path, default=Path("Cargo.lock"))
    parser.add_argument("--package", default="skorupa-lock")
    parser.add_argument("--root", type=Path, help="repository root to check path crates and source replacement in")
    arguments = parser.parse_args()
    lock = tomllib.loads(arguments.lockfile.read_text())
    linked = reachable(lock, arguments.package)
    refused = sorted(name for name, _ in linked if forbidden(name))
    unreviewed = sorted(
        name for name, kind in linked
        if not forbidden(name) and name not in ALLOWED.get(kind, ())
    )
    for name in refused:
        print(f"authd-deps: {arguments.package} links {name} (REQ-AUTH-010)", file=sys.stderr)
    for name in unreviewed:
        print(f"authd-deps: {arguments.package} links unreviewed {name}; review it and add it to ALLOWED", file=sys.stderr)
    problems = source_problems(arguments.root) if arguments.root else []
    for problem in problems:
        print(f"authd-deps: {problem}", file=sys.stderr)
    return 1 if refused or unreviewed or problems else 0


if __name__ == "__main__":
    sys.exit(main())
