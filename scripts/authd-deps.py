#!/usr/bin/env python3
"""Check that `authd` links no D-Bus, network or GUI crate (REQ-AUTH-010).

`skorupa-authd` is a binary of the `skorupa-lock` package, and Cargo records
dependencies per package, so the check covers every crate reachable from that
package in Cargo.lock, including development dependencies. A D-Bus bridge or
a UI belongs in another package.

A crate on the deny list is refused by name. Any other crate that is not on
the allow list is refused until someone has reviewed it and added it there.

    authd-deps.py [--lockfile Cargo.lock] [--package skorupa-lock]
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
# crate includes its pinned revision. Adding a crate, or moving one to another
# origin or revision, is a decision about what `authd` links. `None` is a path
# crate of this workspace.
CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"
PAM_FORK = "git+https://github.com/scrappyworks/rust-pam-client?rev=f70e1dfd5f4eeeecc4435a3b0037e54a1ef317f9"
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


def origin(source: str | None) -> str | None:
    """The source without the resolved commit that a git source ends with."""
    return None if source is None else source.split("#", 1)[0]


def forbidden(name: str) -> bool:
    return any(name == entry or (entry.endswith("-") and name.startswith(entry)) for entry in FORBIDDEN)


def reachable(lock: dict, package: str) -> set[tuple[str, str | None]]:
    """The (name, origin) of every crate that `package` depends on.

    Edges follow the exact package a lock entry names: name, version and
    source, so two crates that share a name keep their own dependencies.
    """
    entries = {}
    for entry in lock.get("package", []):
        entries[(entry["name"], entry["version"], entry.get("source"))] = entry
    roots = [key for key in entries if key[0] == package]
    if not roots:
        raise SystemExit(f"authd-deps: package {package} is not in the lock file")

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
    return {(name, origin(source)) for name, _, source in seen - set(roots)}


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--lockfile", type=Path, default=Path("Cargo.lock"))
    parser.add_argument("--package", default="skorupa-lock")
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
    return 1 if refused or unreviewed else 0


if __name__ == "__main__":
    sys.exit(main())
