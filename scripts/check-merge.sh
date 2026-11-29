#!/usr/bin/env bash
# Keep online RustSec and pinned Nix checks mandatory (REQ-OPS-010/011).
set -euo pipefail

work=$(mktemp -d)
trap 'rm -rf -- "${work:?}"' EXIT
mkdir "$work/cargo"

# Cargo resolves the graph with its usual source cache; cargo-deny fetches
# RustSec into a writable cache without locking the host advisory database.
for manifest in Cargo.toml compositor/Cargo.toml fuzz/Cargo.toml; do
    cargo metadata --locked --all-features --format-version 1 --manifest-path "$manifest" > "$work/metadata.json"
    CARGO_HOME="$work/cargo" cargo deny --locked --manifest-path "$manifest" \
        --metadata-path "$work/metadata.json" --config deny.toml check "$@"
done

cache=${XDG_CACHE_HOME:-$HOME/.cache}
if [[ ! -w $cache || ( -e $cache/nix && ! -w $cache/nix ) ]]; then
    export XDG_CACHE_HOME="$work/cache"
fi

nix --extra-experimental-features 'nix-command flakes' build --no-link \
    .#checks.x86_64-linux.fmt .#checks.x86_64-linux.main .#checks.x86_64-linux.compositor \
    .#checks.x86_64-linux.lint-fuzz .#checks.x86_64-linux.proof-protocol \
    .#checks.x86_64-linux.proof-core .#checks.x86_64-linux.quint-scenarios
