# Velo

A video player for Linux in pure Rust: GPU decode (VA-API, zero-copy into
Vulkan) when the hardware can, pure-Rust CPU decoders when it cannot,
GPU-rendered UI. No FFmpeg, no GTK/Qt.

- H.264, HEVC (8/10-bit), VP8, VP9 on the GPU; H.264 and AV1 (rav1d) on the CPU
- AAC, Opus, Vorbis, FLAC, MP3; sound card is the master clock
- Playback speed 0.25x-3x with pitch kept, SRT/WebVTT subtitles
- Folder playlist, resume where you left off, recent videos on the start screen
- Several windows at once (each its own process), MPRIS (media keys, playerctl)

See [the design](docs/design/2026-12-21-velo-design.md).

## Install

```sh
./scripts/install.sh   # ~/.local/bin/velo, desktop entry and icon; no root
```

## Keys

| Key | Action |
| --- | --- |
| Space, K, right click | play / pause |
| ← / → | seek short step (settings: 3-30 s) |
| Shift+← / →, J / L | seek long step (10 s-5 min) |
| ↑ / ↓, wheel | volume |
| M | mute |
| [ / ] , \ | slower / faster, normal speed |
| 0-9, Home | jump to 0-90 %, start |
| N / P, PageDown / PageUp | next / previous video in the folder |
| V | subtitles on / off |
| S | settings |
| F, double click | fullscreen |
| Ctrl+O | open (Ctrl+Shift+O: in new windows) |
| Ctrl+N | new window |
| Q, Ctrl+W, Esc | quit |

## Build and test

Building needs `nasm`: the AV1 decoder (rav1d) uses hand-written assembly,
without which it is several times slower.

```sh
cargo build --release
cargo test --release --workspace
```

Tests use short clips made by `scripts/make-fixtures.sh` (needs ffmpeg, test-time only).

Longer checks:

```sh
# every video in a folder: start, seek around, play to the end
VELO_CHECK_DIR=~/Videos cargo test --release -p velo check_library -- --ignored --nocapture
# more damaged-file cases (default 30 per format)
VELO_DAMAGE_SEEDS=100 cargo test --release -p velo never_crash_or_hang
```
