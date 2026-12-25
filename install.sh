#!/bin/sh
# curl -fsSL https://git.akotro.dev/akotro/shelfmpv/raw/branch/main/install.sh | sh
set -eu

repo=https://git.akotro.dev/akotro/shelfmpv
bin_dir=${SHELFMPV_INSTALL_DIR:-$HOME/.local/bin}
case $bin_dir in
    /*) ;;
    *) bin_dir=$PWD/$bin_dir ;;
esac

ask() {
    [ -r /dev/tty ] || return 1
    printf '%s [y/N] ' "$1" >/dev/tty
    read -r answer </dev/tty
    [ "$answer" = y ] || [ "$answer" = Y ]
}

case $(uname -s)-$(uname -m) in
    Linux-x86_64) target=x86_64-unknown-linux-musl ;;
    Linux-aarch64 | Linux-arm64) target=aarch64-unknown-linux-musl ;;
    *)
        command -v cargo >/dev/null || {
            echo "No prebuilt shelfmpv for $(uname -sm). Install Rust from https://rustup.rs and run this again." >&2
            exit 1
        }
        cargo install --locked --git "$repo"
        target=
        ;;
esac

if [ -n "$target" ]; then
    tag=$(curl -fsSL -o /dev/null -w '%{url_effective}' "$repo/releases/latest")
    tag=${tag##*/}
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    cd "$tmp"
    curl -fsSL -O "$repo/releases/download/$tag/shelfmpv-$target.tar.gz" -O "$repo/releases/download/$tag/SHA256SUMS"
    grep " shelfmpv-$target.tar.gz\$" SHA256SUMS | sha256sum -c - >/dev/null
    tar -xzf "shelfmpv-$target.tar.gz"
    mkdir -p "$bin_dir"
    mv shelfmpv "$bin_dir/"
    echo "Installed shelfmpv $tag to $bin_dir"
    case :$PATH: in
        *:"$bin_dir":*) ;;
        *) echo "$bin_dir is not on your PATH, add it to run shelfmpv." ;;
    esac
fi

command -v mpv >/dev/null && exit
sudo=
[ "$(id -u)" = 0 ] || sudo=sudo
for pm in apt-get dnf pacman zypper apk brew; do
    command -v $pm >/dev/null && break
    pm=
done
case $pm in
    apt-get) cmd="$sudo apt-get install -y mpv" ;;
    dnf) cmd="$sudo dnf install -y mpv" ;;
    pacman) cmd="$sudo pacman -S --needed mpv" ;;
    zypper) cmd="$sudo zypper install mpv" ;;
    apk) cmd="$sudo apk add mpv" ;;
    brew) cmd="brew install mpv" ;;
    *) cmd= ;;
esac
if [ -n "$cmd" ] && ask "shelfmpv plays in mpv, which is not installed. Run '$cmd'?"; then
    $cmd
else
    echo "shelfmpv needs mpv to play: https://mpv.io/installation/"
fi
