#!/bin/sh
# Installs the latest release of Velo for the current user, without root:
#
#   curl -fsSL https://raw.githubusercontent.com/Matnazar-Matnazarov/velo/main/install.sh | sh
#
# The same line again updates it. To take it away again:
#
#   curl -fsSL https://raw.githubusercontent.com/Matnazar-Matnazarov/velo/main/install.sh | sh -s -- --uninstall
#
# VELO_VERSION=0.4.0 picks a version, VELO_PREFIX another folder than ~/.local,
# and VELO_URL another place to load the files from.
# To build Velo from its source instead, use scripts/install.sh.
set -eu

repo=https://github.com/Matnazar-Matnazarov/velo

say() { printf '%s\n' "$*"; }
fail() {
  printf 'velo: %s\n' "$*" >&2
  exit 1
}

# load URL FILE: goes on where it stopped when the network breaks off.
load() {
  # Shown to people only: seven megabytes can take a while.
  bar=-s
  case $2 in *.tar.gz) [ ! -t 2 ] || bar=--progress-bar ;; esac
  http=
  for wait in 1 1 2 3 5 0; do
    code=0
    if command -v curl >/dev/null 2>&1; then
      # shellcheck disable=SC2086
      curl -fL $bar $http -C - --connect-timeout 20 --speed-limit 1 --speed-time 30 -o "$2" "$1" || code=$?
      gone=22
    elif command -v wget >/dev/null 2>&1; then
      wget -q -c -T 30 -t 1 -O "$2" "$1" || code=$?
      gone=8
    else
      fail "curl or wget is needed"
    fi
    [ "$code" != 0 ] || return 0
    # The server answers that there is no such file: no use in asking again.
    [ "$code" != "$gone" ] || return 1
    # Some networks break HTTP/2 only.
    http=--http1.1
    sleep "$wait"
  done
  return 1
}

# How to get the libraries on this system.
packages() {
  id=
  # shellcheck source=/dev/null
  [ ! -r /etc/os-release ] || id=$(. /etc/os-release && echo "${ID:-} ${ID_LIKE:-}")
  case " $id " in
    *" arch "*) echo "sudo pacman -S --needed libva alsa-lib" ;;
    *" debian "* | *" ubuntu "*)
      # Newer ones call it otherwise.
      alsa=libasound2t64
      apt-cache show "$alsa" >/dev/null 2>&1 || alsa=libasound2
      echo "sudo apt install libva2 libva-drm2 $alsa"
      ;;
    *" fedora "* | *" rhel "*) echo "sudo dnf install libva alsa-lib" ;;
    *" suse "* | *" opensuse "*) echo "sudo zypper install libva2 libva-drm2 libasound2" ;;
    *) echo "the packages with libva, libva-drm and libasound (ALSA)" ;;
  esac
}

# The desktop looks at its lists of programs and icons again.
refresh() {
  update-desktop-database "$prefix/share/applications" >/dev/null 2>&1 || true
  # Only a cache that is there already: a new one would hide later icons.
  [ ! -e "$prefix/share/icons/hicolor/icon-theme.cache" ] ||
    gtk-update-icon-cache -q "$prefix/share/icons/hicolor" >/dev/null 2>&1 || true
}

uninstall() {
  [ -e "$prefix/bin/velo" ] || fail "there is no $prefix/bin/velo"
  rm -f "$prefix/bin/velo" \
    "$prefix/share/applications/velo.desktop" \
    "$prefix/share/icons/hicolor/scalable/apps/velo.svg" \
    "$prefix/share/metainfo/io.github.matnazar_matnazarov.velo.metainfo.xml" \
    "$prefix/share/licenses/velo-player/LICENSE" \
    "$prefix/share/licenses/velo-player/THIRD-PARTY.html"
  rmdir "$prefix/share/licenses/velo-player" 2>/dev/null || true
  refresh
  say "Velo is gone. Its settings are still in ${XDG_CONFIG_HOME:-$HOME/.config}/velo."
}

install_velo() {
  [ "$(uname -s)" = Linux ] || fail "this is for Linux; for Windows see $repo#install"
  case $(uname -m) in
    x86_64 | amd64) ;;
    *) fail "there is no ready-made Velo for $(uname -m); see $repo#from-source" ;;
  esac
  if [ -n "${VELO_URL:-}" ]; then
    from=$VELO_URL
  elif [ -n "${VELO_VERSION:-}" ]; then
    from=$repo/releases/download/v${VELO_VERSION#v}
  else
    from=$repo/releases/latest/download
  fi

  work=$(mktemp -d)
  trap 'rm -rf "$work"' EXIT
  trap 'exit 1' HUP INT TERM
  load "$from/SHA256SUMS" "$work/sums" || fail "cannot load $from/SHA256SUMS"
  line=$(grep -E '^[0-9a-f]{64} [ *]velo-[0-9A-Za-z.+-]+-linux-x86_64\.tar\.gz$' "$work/sums" | head -n 1)
  file=${line#*velo-}
  [ -n "$line" ] || fail "this release has nothing for Linux"
  file=velo-$file
  version=${file#velo-}
  version=${version%-linux-x86_64.tar.gz}
  say "Loading Velo $version"
  load "$from/$file" "$work/$file" || fail "cannot load $from/$file"
  (cd "$work" && printf '%s\n' "$line" | sha256sum -c - >/dev/null 2>&1) ||
    fail "$file is not what the release says it is; nothing was installed"
  tar -xzf "$work/$file" -C "$work"
  new=$work/${file%.tar.gz}

  # Try it before anything on the computer changes.
  if ! said=$("$new/bin/velo" --version 2>&1); then
    if ldd "$new/bin/velo" 2>&1 | grep -q 'GLIBC_[0-9.]*. not found'; then
      fail "this system is too old: glibc 2.36 or newer is needed; see $repo#from-source"
    fi
    missing=$(ldd "$new/bin/velo" 2>/dev/null | sed -n 's/^[[:space:]]*\([^ ]*\) => not found.*/\1/p' | tr '\n' ' ')
    [ -n "$missing" ] || fail "it does not start here: $said"
    printf 'velo: these libraries are missing: %s\n\n  %s\n\nInstall them, then run this again.\n' \
      "$missing" "$(packages)" >&2
    exit 1
  fi

  mkdir -p "$prefix/bin"
  # Copied next to the old one and moved over it: a Velo that is running stays
  # as it is, and nobody finds half a program.
  cp "$new/bin/velo" "$prefix/bin/.velo.new"
  chmod 755 "$prefix/bin/.velo.new"
  mv -f "$prefix/bin/.velo.new" "$prefix/bin/velo"
  (cd "$new/share" && find . -type f) | while IFS= read -r f; do
    mkdir -p "$prefix/share/$(dirname "$f")"
    cp "$new/share/$f" "$prefix/share/$f"
    chmod 644 "$prefix/share/$f"
  done
  # The desktop does not always look for programs where a terminal does.
  case $prefix in
    *[!A-Za-z0-9/._\ -]*) program= ;;
    *\ *) program="\"$prefix/bin/velo\"" ;;
    *) program=$prefix/bin/velo ;;
  esac
  [ -z "$program" ] || sed -i "s|^Exec=velo|Exec=$program|" "$prefix/share/applications/velo.desktop"
  refresh

  say "Installed $said into $prefix/bin/velo"
  other=$(command -v velo 2>/dev/null || true)
  if [ -z "$other" ]; then
    say "It is in the menu of your desktop. For the terminal, add $prefix/bin to PATH."
  elif [ "$other" != "$prefix/bin/velo" ]; then
    say "Note: in a terminal, velo is still $other."
  fi
}

prefix=${VELO_PREFIX:-$HOME/.local}
# At the very end, so that a download that stops half way does nothing.
case ${1:-} in
  "") install_velo ;;
  --uninstall) uninstall ;;
  *) fail "unknown option $1 (there is only --uninstall)" ;;
esac
