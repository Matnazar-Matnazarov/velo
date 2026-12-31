#!/bin/sh
# Makes the package for Arch Linux out of the .tar.gz in dist/, and the lists
# velo.db and velo.files next to it. With them a release is a repository that
# pacman and yay understand. Runs on Arch Linux, and not as root: makepkg
# refuses that.
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
dist="$PWD/dist"
archive="velo-$version-linux-x86_64.tar.gz"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cp "$dist/$archive" packaging/aur/velo-player-bin/PKGBUILD "$work"
cd "$work"

# The recipe names the last release. This one may not be published yet, so its
# archive lies here already, and makepkg does not ask the network for it.
sum=$(sha256sum "$archive" | cut -d' ' -f1)
sed -i "s/^pkgver=.*/pkgver=$version/; s/^pkgrel=.*/pkgrel=1/; s/^sha256sums=.*/sha256sums=('$sum')/" PKGBUILD
# Said here, because makepkg would take the name and address of whoever runs it.
export PACKAGER="Matnazar Matnazarov <https://github.com/Matnazar-Matnazarov>"
export PKGEXT=.pkg.tar.zst PKGDEST="$work" BUILDDIR="$work/build"
makepkg --nodeps

package="velo-player-bin-$version-1-x86_64.pkg.tar.zst"
repo-add velo.db.tar.gz "$package"
# Both names are links, and a release holds only files.
cp -L "$package" velo.db velo.files "$dist"
ls -l "$dist"
