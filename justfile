build:
    cargo build

test:
    cargo nextest run

run args="":
    cargo run -- {{args}}

check:
    nix-fast-build

# CI's release job (.forgejo/workflows/ci.yml) creates the Forgejo release once the tag's build passes.
# Release X.Y.Z from main: version in Cargo.toml and Cargo.lock (the flake reads it), commit, tag vX.Y.Z, push.
release version:
    #!/usr/bin/env bash
    set -euo pipefail
    tag=v{{ version }}
    fail() { echo "$1" >&2; exit 1; }
    [[ "{{ version }}" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "version must be X.Y.Z"
    [ "$(git branch --show-current)" = main ] || fail "release from main"
    [ -z "$(git status --porcelain --untracked-files=no)" ] || fail "commit or stash your changes first"
    git fetch -q origin main --tags
    git merge-base --is-ancestor origin/main HEAD || fail "main is behind origin/main"
    ! git rev-parse -q --verify "refs/tags/$tag" >/dev/null || fail "$tag exists"
    previous=$(git describe --tags --abbrev=0 --match 'v*' 2>/dev/null || true)
    git log --oneline ${previous:+$previous..}HEAD
    read -rp "Release $tag with these commits (after ${previous:-the first commit})? [y/N] " ok
    [ "$ok" = y ] || exit 1
    sed -i '0,/^version = ".*"/s//version = "{{ version }}"/' Cargo.toml
    cargo update --workspace --offline -q
    git commit -qam "release: $tag"
    git tag -a "$tag" -m "$tag"
    git push --atomic origin main "$tag"
