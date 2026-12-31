#!/bin/sh
# Tries install.sh on a system where nothing is prepared, as root in a
# container: scripts/try-install.sh. What it says about missing libraries is
# taken at its word.
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
if command -v apt-get >/dev/null; then
  apt-get update -qq
  apt-get install -y -qq --no-install-recommends curl ca-certificates >/dev/null
elif command -v pacman >/dev/null; then
  pacman -Sy >/dev/null
elif command -v zypper >/dev/null; then
  zypper -q install -y tar gzip findutils >/dev/null
fi

if said=$(sh "$here/install.sh" 2>&1); then
  echo "the libraries were there already"
else
  echo "$said"
  [ ! -e "$HOME/.local/bin/velo" ] || { echo "installed all the same"; exit 1; }
  advice=$(echo "$said" | sed -n 's/^  sudo //p')
  [ -n "$advice" ] || { echo "no advice"; exit 1; }
  case $advice in
    pacman*) advice="$advice --noconfirm" ;;
    *) advice=$(echo "$advice" | sed 's/ install / install -y /') ;;
  esac
  $advice >/dev/null 2>&1 || { echo "bad advice: $advice"; exit 1; }
fi

sh "$here/install.sh"
"$HOME/.local/bin/velo" --version
grep -q "^Exec=$HOME/.local/bin/velo %[FU]" "$HOME/.local/share/applications/velo.desktop"
sh "$here/install.sh" # over itself
sh "$here/install.sh" --uninstall
left=$(find "$HOME/.local" -type f ! -name mimeinfo.cache)
[ -z "$left" ] || { echo "left behind: $left"; exit 1; }
