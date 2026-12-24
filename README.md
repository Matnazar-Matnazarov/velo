# Velo

A video player for Linux in pure Rust: GPU decode (VA-API, zero-copy into
Vulkan) when the hardware can, pure-Rust CPU decoders when it cannot,
GPU-rendered UI. No FFmpeg, no GTK/Qt.

- H.264, HEVC (8/10-bit), VP8, VP9 on the GPU; H.264 and AV1 (rav1d) on the CPU
- MP4, MOV, MKV, WebM and MPEG transport streams (`.ts`, `.m2ts`)
- AAC, Opus, Vorbis, FLAC, MP3, MP2; sound card is the master clock
- Volume up to 200 % (keys and wheel) without crackling
- A picture of the place under the pointer on the seek bar
- Playback speed 0.25x-3x with pitch kept, SRT/WebVTT subtitles
- Folder playlist with repeat (off, all, one, stop at the end) and shuffle; the
  list shows a picture, the length and the size of every video, and plays a
  short silent piece of the one under the pointer. Files that cannot be played
  are passed over
- A-B range: marks on the seek bar that can be dragged, with the frames between
  them shown above it
- Everything within reach: playback in the middle of the control bar, volume on
  the left, tools on the right, and a menu under the right mouse button
- Start screen with the recent videos: picture, length and how far you were
- Light: skips the graphics drivers of cards you do not have, sends pictures to
  the GPU only while the window is drawn, and reads the index of long MP4 files
  without spreading it out in memory
- Interface in Uzbek, Russian and English (settings, last tab)
- Frame stepping, chapters, saving the current picture (camera button:
  PNG in `Pictures/Velo` and on the clipboard)
- Audio track choice; subtitles from files or inside MKV/MP4, with delay and size
- Aspect ratio, zoom, rotation (phone videos turn by themselves), brightness,
  contrast, saturation
- Resume where you left off
- Keeps the screen on while playing, and only then
- Several windows at once (each its own process), MPRIS (media keys, playerctl)

See [the design](docs/design/2026-12-21-velo-design.md).

## Install

```sh
./scripts/install.sh   # ~/.local/bin/velo, desktop entry and icon; no root
```

## Keys

| Key | Action |
| --- | --- |
| Space, K, click | play / pause |
| Right click, Menu key | menu (↑ / ↓ and Enter work in it) |
| ← / → | seek short step (settings: 3-30 s) |
| Shift+← / →, J / L | seek long step (10 s-5 min) |
| ↑ / ↓, wheel | volume |
| M | mute |
| [ / ] , \ | slower / faster, normal speed |
| 0-9, Home | jump to 0-90 %, start |
| N / P, PageDown / PageUp | next / previous video in the folder |
| R | repeat: next in folder, all, one, stop at the end |
| X | shuffle |
| Tab | list of videos |
| B, A-B button | A-B range: set start, set end, clear. Drag the marks to change it, click its frames to go there. B counts as the end of the video: "repeat one" loops the range, other modes go on to the next video and drop it |
| , / . | previous / next frame |
| Ctrl+← / → | previous / next chapter |
| A | next audio track |
| V, Shift+V | subtitles on / off, next subtitle track |
| G / H | subtitles earlier / later |
| Z | aspect: original, fill, stretch, 16:9, 4:3 |
| Ctrl+wheel, Ctrl+Plus / Minus / 0 | zoom (drag to move the picture) |
| T | rotate 90° |
| C | save the current picture and copy it |
| I | technical details |
| F1, ? | all keys |
| S | settings |
| F, double click | fullscreen (double click on the title: maximize) |
| Click on the length | show the time left instead |
| Ctrl+O | open (Ctrl+Shift+O: in new windows) |
| Ctrl+N | new window |
| Q, Ctrl+W, Esc | quit |

## Build and test

Building needs `nasm`: the AV1 decoder (rav1d) uses hand-written assembly,
without which it is several times slower.

```sh
cargo build --release
./scripts/check.sh   # lints and tests, before a merge
```

Tests use short clips made by `scripts/make-fixtures.sh` (needs ffmpeg, test-time only).

Longer checks:

```sh
# pictures of the interface in many states, to look at without opening a window
VELO_UI_SHOTS=/tmp/ui cargo test --release -p velo gallery -- --ignored
# every video in a folder: start, seek around, play to the end
VELO_CHECK_DIR=~/Videos cargo test --release -p velo check_library -- --ignored --nocapture
# more damaged-file cases (default 30 per format)
VELO_DAMAGE_SEEDS=100 cargo test --release -p velo never_crash_or_hang
```
