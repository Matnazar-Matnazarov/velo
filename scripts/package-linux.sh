#!/bin/sh
# Builds what a release offers for Linux into dist/: .tar.gz, .deb and .rpm.
# Needs cargo-about, cargo-deb and cargo-generate-rpm.
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
rm -rf dist
mkdir -p dist
cargo about generate packaging/third-party.hbs -o THIRD-PARTY.html
cargo build --release --locked -p velo

name="velo-$version-linux-x86_64"
into="$CARGO_TARGET_DIR/$name"
rm -rf "$into"
install -Dm755 "$CARGO_TARGET_DIR/release/velo" "$into/bin/velo"
install -Dm644 assets/velo.desktop "$into/share/applications/velo.desktop"
install -Dm644 assets/velo.svg "$into/share/icons/hicolor/scalable/apps/velo.svg"
install -Dm644 assets/velo.metainfo.xml \
  "$into/share/metainfo/io.github.matnazar_matnazarov.velo.metainfo.xml"
install -Dm644 -t "$into/share/licenses/velo-player" LICENSE THIRD-PARTY.html
tar -C "$CARGO_TARGET_DIR" --owner=0 --group=0 -czf "dist/$name.tar.gz" "$name"

cargo deb --no-build --no-strip -p velo -o "dist/velo-player_${version}_amd64.deb"
cargo generate-rpm -p crates/velo --target-dir "$CARGO_TARGET_DIR" -o "dist/velo-player-$version.x86_64.rpm"
ls -l dist
