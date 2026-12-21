#!/bin/sh
# Builds velo and installs it for the current user (no root):
#   ~/.local/bin/velo and a desktop entry so file managers offer "Open with velo".
# It does not change the default video player.
set -eu
cd "$(dirname "$0")/.."
cargo build --release -p velo
target=$(cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
install -Dm755 "$target/release/velo" "$HOME/.local/bin/velo"
install -Dm644 assets/velo.desktop "$HOME/.local/share/applications/velo.desktop"
install -Dm644 assets/velo.svg "$HOME/.local/share/icons/hicolor/scalable/apps/velo.svg"
gtk-update-icon-cache -q "$HOME/.local/share/icons/hicolor" 2>/dev/null || true
# Leftovers from when the player was called kino.
rm -f "$HOME/.local/bin/kino" "$HOME/.local/share/applications/kino.desktop"
update-desktop-database "$HOME/.local/share/applications" 2>/dev/null || true
echo "installed: $HOME/.local/bin/velo"
