#!/bin/sh
# Brings the AUR packages to a released version and publishes them:
#   scripts/aur.sh 0.2.0
# Needs an AUR account with your SSH key. With --dry-run nothing is pushed.
set -eu
cd "$(dirname "$0")/.."
version=${1:?version}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
for name in velo-player-bin velo-player; do
  dir="packaging/aur/$name"
  sed -i "s/^pkgver=.*/pkgver=$version/; s/^pkgrel=.*/pkgrel=1/" "$dir/PKGBUILD"
  (cd "$dir" && updpkgsums && makepkg --printsrcinfo > .SRCINFO)
  if [ "${2:-}" = --dry-run ]; then
    continue
  fi
  git clone "ssh://aur@aur.archlinux.org/$name.git" "$work/$name"
  cp "$dir/PKGBUILD" "$dir/.SRCINFO" "$work/$name/"
  git -C "$work/$name" add PKGBUILD .SRCINFO
  if git -C "$work/$name" diff --cached --quiet; then
    echo "$name: nothing new"
    continue
  fi
  git -C "$work/$name" commit -m "$version"
  git -C "$work/$name" push origin HEAD:master
done
