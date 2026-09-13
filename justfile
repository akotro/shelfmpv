build:
    cargo build

test:
    cargo nextest run

run args="":
    cargo run --release -- {{args}}

check:
    nix-fast-build
