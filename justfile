build:
    cargo build

test:
    cargo nextest run

run args="":
    cargo run -- {{args}}

check:
    nix-fast-build

release version:
    git diff --quiet HEAD
    sed -i 's/^version = ".*"/version = "{{version}}"/' Cargo.toml
    cargo update --workspace --offline
    git commit -am "release: v{{version}}"
    git tag v{{version}}
    git push --atomic origin HEAD v{{version}}
