build:
    cargo build

test:
    cargo nextest run

run args="":
    cargo run -- {{args}}

check:
    nix-fast-build
