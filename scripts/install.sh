#!/bin/sh
# Builds kino and installs it for the current user (no root):
#   ~/.local/bin/kino and a desktop entry so file managers offer "Open with kino".
# It does not change the default video player.
set -eu
cd "$(dirname "$0")/.."
cargo build --release -p kino
target=$(cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
install -Dm755 "$target/release/kino" "$HOME/.local/bin/kino"
install -Dm644 assets/kino.desktop "$HOME/.local/share/applications/kino.desktop"
update-desktop-database "$HOME/.local/share/applications" 2>/dev/null || true
echo "installed: $HOME/.local/bin/kino"
