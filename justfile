build:
    cargo build

test:
    cargo nextest run
    system=$(nix eval --impure --raw --expr builtins.currentSystem) && \
      nom build --no-link .#checks.$system.player .#checks.$system.plex .#checks.$system.jellyfin

run args="":
    cargo run --release -- {{args}}

check:
    nix-fast-build
