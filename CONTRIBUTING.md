# Contributing to Velo

Thank you for helping. Small fixes can go straight into a pull request. For
something larger, please open an issue first, so nobody works in vain.

## Reporting a bug

What helps most:

- the version (`velo --version`), the system and the graphics card
- what <kbd>I</kbd> shows while the video plays
- the output of `RUST_LOG=velo=debug velo file.mkv`
- the file, or the first megabytes of it, if you may share it

`velo --cpu file.mkv` tells whether the graphics driver has a part in it.

## Building

Rust 1.95 or newer and `nasm`, and on Linux:

```sh
sudo pacman -S nasm clang libva mesa alsa-lib                                               # Arch
sudo apt install nasm clang libclang-dev libva-dev libgbm-dev libasound2-dev pkg-config    # Debian, Ubuntu
sudo dnf install nasm clang-devel libva-devel mesa-libgbm-devel alsa-lib-devel              # Fedora
```

On Windows: the Visual Studio Build Tools with C++.

```sh
cargo run --release -- film.mkv
```

A debug build is too slow to play video.

## Checking

```sh
./scripts/make-fixtures.sh   # once: short test clips, needs ffmpeg
./scripts/check.sh           # lints and tests, about two minutes
```

Tests that need a graphics card, a sound card or the clips skip themselves
without them. Further checks:

```sh
# pictures of the interface in many states, without opening a window
VELO_UI_SHOTS=/tmp/ui cargo test --release -p velo gallery -- --ignored
# every video in a folder: start, seek around, play to the end
VELO_CHECK_DIR=~/Videos cargo test --release -p velo check_library -- --ignored --nocapture
# more damaged files (30 per format otherwise)
VELO_DAMAGE_SEEDS=100 cargo test --release -p velo never_crash_or_hang
# how fast a file is decoded
velo --bench --gpu film.mkv
```

## Writing code

- Comments and names in English, in full sentences that say *why*.
- Lines up to 120 columns: `rustfmt --edition 2024 --config max_width=120,use_small_heuristics=Max`.
- `unsafe` only at the edge to drivers and the system, with a `SAFETY` comment.
- Velo stays small: a new dependency needs a good reason, and FFmpeg is not one.
- What only one system can do goes into `crates/velo/src/desktop/`.
- A change to the interface comes with a picture from the gallery.

## Adding a language

Add a variant to `Lang` and a column to both tables in
`crates/velo/src/lang.rs`. A missing word does not compile, so nothing can be
forgotten.

## Releasing

1. Set the version in `Cargo.toml` and in `assets/velo.metainfo.xml`, and write
   its section in `CHANGELOG.md`.
2. Tag the merged commit: `git tag v0.2.0 && git push origin v0.2.0`. The
   `release` workflow builds the packages and publishes them.
   Among them is the package for Arch Linux with the lists that pacman reads,
   so whoever has added the repository gets the new version by itself.
3. `./scripts/aur.sh 0.2.0 --dry-run` brings the recipes in `packaging/aur` to
   the new version; commit them. Without `--dry-run` it also publishes them in
   the AUR, which needs an account there.
