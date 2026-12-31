<div align="center">

<img src="assets/velo.svg" width="96" alt="">

# Velo

**A fast, light video player for Linux and Windows, written in Rust.**<br>
No FFmpeg, no GTK, no Qt.

[![check](https://github.com/Matnazar-Matnazarov/velo/actions/workflows/check.yml/badge.svg)](https://github.com/Matnazar-Matnazarov/velo/actions/workflows/check.yml)
[![release](https://img.shields.io/github/v/release/Matnazar-Matnazarov/velo)](https://github.com/Matnazar-Matnazarov/velo/releases/latest)
[![license](https://img.shields.io/badge/license-MIT-blue)](LICENSE)

[Install](#install) · [Features](#features) · [Keys](#keys) · [How it works](#how-it-works) · [Contributing](CONTRIBUTING.md)

<img src="docs/images/player.png" alt="Velo playing a film, with its controls at the bottom">

</div>

## Why Velo

- **Light.** A third of the memory of mpv for the same film, well under half of
  that of VLC, and the least processor time of the three.
- **No broken pictures.** After a seek or in a damaged file, Velo waits for the
  next clean picture instead of showing grey and green blocks.
- **Straight from the graphics card.** On Linux a decoded picture is shown from
  the memory it was decoded into, without a copy.
- **Everything within reach.** Playback in the middle, volume on the left, tools
  on the right, and the rest under the right mouse button.

The same H.264 film (1920×834, 30 pictures a second), playing in a visible window:

| | Memory | CPU (of one core) |
| --- | ---: | ---: |
| **Velo 0.4.0** | **66–71 MB** | **6–7 %** |
| mpv 0.42.0, `--hwdec=auto` | 220–222 MB | 12–14 % |
| VLC 3.0.24 | 168–169 MB | 10–12 % ¹ |

<sub>One computer: Arch Linux, niri (Wayland), Intel UHD Graphics, VA-API. Memory is the proportional set size (PSS), CPU the mean of 10 seconds, both the range of three runs. ¹ VLC opened a larger window than the others, so its numbers are not quite comparable. Other hardware will give other numbers.</sub>

## Install

**Linux**, any distribution from 2023 on:

```sh
curl -fsSL https://raw.githubusercontent.com/Matnazar-Matnazarov/velo/main/install.sh | sh
```

**Windows** 10 and 11, in PowerShell:

```powershell
irm https://raw.githubusercontent.com/Matnazar-Matnazarov/velo/main/install.ps1 | iex
```

Both take the latest release, compare it with its checksum and install it for
you alone, without root or administrator rights. The same line again updates
Velo. If a library is missing, the script on Linux names the command that
installs it, and changes nothing.

<details>
<summary>A certain version, or removing Velo</summary>

```sh
url=https://raw.githubusercontent.com/Matnazar-Matnazarov/velo/main/install.sh
curl -fsSL $url | VELO_VERSION=0.4.0 sh        # a certain version
curl -fsSL $url | sh -s -- --uninstall         # remove it; the settings stay
```

On Windows it is under *Settings › Apps › Installed apps*. It goes into
`~/.local` on Linux and `%LOCALAPPDATA%\Programs\Velo` on Windows.
</details>

### Packages for Debian, Ubuntu, Fedora, openSUSE

Take the `.deb` or `.rpm` from the [latest release](https://github.com/Matnazar-Matnazarov/velo/releases/latest):

```sh
sudo apt install ./velo-player_*_amd64.deb   # Debian 12, Ubuntu 24.04 and newer
sudo dnf install ./velo-player-*.x86_64.rpm  # Fedora
```

There is also a `.tar.gz` for everything else with glibc 2.36 or newer. It needs
`libva` and `alsa-lib`.

### Package for Arch Linux

Every release is also a repository for pacman. Add it once, and `pacman -Syu`
or `yay` updates Velo together with everything else:

```sh
sudo tee -a /etc/pacman.conf <<'END'

[velo]
SigLevel = Optional TrustAll
Server = https://github.com/Matnazar-Matnazarov/velo/releases/latest/download
END
sudo pacman -Syu velo-player-bin
```

The package is not signed. `TrustAll` means that you trust what this project
publishes on GitHub, as you do with the line at the top, and it holds for this
repository alone.

<details>
<summary>Building it on your computer</summary>

```sh
git clone --depth 1 https://github.com/Matnazar-Matnazarov/velo
cd velo/packaging/aur/velo-player
makepkg -si
```
</details>

It is not in the AUR: new accounts cannot be registered there for now.

### Windows by hand

Run `velo-…-setup.exe` from the [latest release](https://github.com/Matnazar-Matnazarov/velo/releases/latest),
or unpack the `.zip`. The program is not signed, so SmartScreen may ask first:
*More info*, *Run anyway*.

HEVC and VP9 need Microsoft's *HEVC Video Extensions* and *VP9 Video Extensions*
from the Store, which many computers already have.

### From source

Needs Rust 1.95 or newer and `nasm`; on Linux also `clang`, `libva`, `libgbm` and `alsa-lib` with their headers
([the packages](CONTRIBUTING.md#building)).

```sh
git clone https://github.com/Matnazar-Matnazarov/velo
cd velo
./scripts/install.sh        # Linux: builds it and puts it into ~/.local
cargo build --release       # or only build it
```

## Features

| | |
| --- | --- |
| <img src="docs/images/list.webp" alt="The list of videos"> | **Playlist of the folder**<br>Every video with a picture, its length and size. The one under the pointer plays a short silent piece. Repeat and shuffle are at the top. |
| <img src="docs/images/settings-picture.webp" alt="Settings of the picture"> | **Picture and sound**<br>Aspect, zoom, brightness, contrast and saturation. Volume up to 200 % without crackling. Speed from 0.25× to 3× with the pitch kept. |
| <img src="docs/images/menu.webp" alt="The menu"> | **A menu that does it**<br>Speed, tracks, subtitles, turning and more under the right mouse button, one click away, with the key next to each. |
| <img src="docs/images/subtitles.webp" alt="Styled subtitles"> | **Subtitles as they were made**<br>SubStation files with their fonts, colours, places, movement and karaoke; the fonts come from the video or the system. Plain ones in the size you like. |
| <img src="docs/images/welcome.webp" alt="The start screen"> | **Start screen**<br>Recent videos and how far you were in each. |

Also:

- HDR10 and HLG videos in the right colours on an ordinary screen
- turning the picture left, right and upside down, and mirroring it
- pictures over the seek bar, chapters, stepping by single frames
- audio and subtitle tracks, subtitles from files, as text or as pictures, their delay and size
- A-B repeat with marks you can drag and the frames between them
- the current picture as PNG and on the clipboard
- videos from the web and live television (HLS), by their address
- media keys: MPRIS on Linux, the media overlay on Windows
- the interface in English, Uzbek and Russian

### What it plays

| | Linux | Windows |
| --- | --- | --- |
| H.264 | GPU, CPU | GPU, CPU |
| HEVC, 8 and 10 bit | GPU | GPU, with the extension |
| VP9 | GPU | GPU, with the extension |
| VP8 | GPU | where Windows has a decoder |
| AV1 | GPU, CPU | GPU with the extension, CPU |
| MPEG-2, MPEG-1 | CPU | CPU |

**Containers:** MP4, MOV, MKV, WebM, MPEG transport streams (`.ts`, `.m2ts`) and
program streams (`.mpg`, and `.vob` of DVDs without copy protection).<br>
**Audio:** AAC and HE-AAC, AC-3, E-AC-3, DTS, TrueHD, Opus, Vorbis, FLAC, MP3, MP2, PCM.

Interlaced video, as from television, DVDs and camcorders, is shown without combs
on what moves.

Surround sound goes to every speaker there is, up to 7.1, and is mixed for two
with speech in the middle. Of DTS-HD the DTS core is played, and of Dolby Atmos
its 7.1 channels.

**Subtitles:** SRT, WebVTT, SSA, ASS and the text of MP4, inside the video or next
to it. Also those that are pictures: of Blu-rays (PGS, `.sup`), of DVDs (VobSub, `.idx`
with `.sub`) and of European television (DVB). A film copied from a DVD has its
languages and colours when the `.IFO` file is still beside it. Arabic and Indic letters
are not joined yet, and the effects `Banner` and `Scroll` stand still.

**From the web:** the address of a video file, `http` or `https`, plays like a file on
the disk: <kbd>Ctrl</kbd>+<kbd>V</kbd> opens the one on the clipboard, and so does
`velo https://…` in a terminal. Only what is needed is loaded, so jumping to the end of a
long film does not wait for the rest. When the network is slow or gone for a while, the
picture stands still and goes on by itself.

Live television and films that come in pieces (HLS, `.m3u8`) play too. The quality follows
the network, and never goes above what the screen can show. What shops lock with DRM does
not play.

Not there yet: AVI and WMV files, DivX and VC-1, the menus of DVDs, and teletext.

## Keys

| Key | Action |
| --- | --- |
| <kbd>Space</kbd>, <kbd>K</kbd>, click | play / pause |
| <kbd>←</kbd> / <kbd>→</kbd> | seek a short step (3–30 s, in the settings) |
| <kbd>Shift</kbd>+<kbd>←</kbd> / <kbd>→</kbd>, <kbd>J</kbd> / <kbd>L</kbd> | seek a long step (10 s – 5 min) |
| <kbd>↑</kbd> / <kbd>↓</kbd>, wheel | volume |
| <kbd>F</kbd>, double click | fullscreen |
| <kbd>N</kbd> / <kbd>P</kbd> | next / previous video in the folder |
| <kbd>Tab</kbd> | list of videos |
| <kbd>V</kbd> | subtitles on / off |
| Right click, <kbd>Menu</kbd> | menu |
| <kbd>F1</kbd>, <kbd>?</kbd> | all keys |

<details>
<summary>All keys</summary>

| Key | Action |
| --- | --- |
| <kbd>M</kbd> | mute |
| <kbd>[</kbd> / <kbd>]</kbd>, <kbd>\</kbd> | slower / faster, normal speed |
| <kbd>0</kbd>–<kbd>9</kbd>, <kbd>Home</kbd> | jump to 0–90 %, start |
| <kbd>PageDown</kbd> / <kbd>PageUp</kbd> | next / previous video |
| <kbd>R</kbd> | repeat: next in folder, all, one, stop at the end |
| <kbd>X</kbd> | shuffle |
| <kbd>B</kbd> | A-B range: set start, set end, clear. B counts as the end of the video: "repeat one" loops the range |
| <kbd>,</kbd> / <kbd>.</kbd> | previous / next frame |
| <kbd>Ctrl</kbd>+<kbd>←</kbd> / <kbd>→</kbd> | previous / next chapter |
| <kbd>A</kbd> | next audio track |
| <kbd>Shift</kbd>+<kbd>V</kbd> | next subtitle track |
| <kbd>G</kbd> / <kbd>H</kbd> | subtitles earlier / later |
| <kbd>Z</kbd> | aspect: original, fill, stretch, 16:9, 4:3 |
| <kbd>Ctrl</kbd>+wheel, <kbd>Ctrl</kbd>+<kbd>+</kbd> / <kbd>-</kbd> / <kbd>0</kbd> | zoom (drag to move the picture) |
| <kbd>T</kbd> / <kbd>Shift</kbd>+<kbd>T</kbd> | turn right / left |
| <kbd>E</kbd> / <kbd>Shift</kbd>+<kbd>E</kbd> | mirror left to right / top to bottom |
| <kbd>C</kbd> | save the current picture and copy it |
| <kbd>I</kbd> | technical details |
| <kbd>S</kbd> | settings |
| Click on the length | show the time left instead |
| Double click on the title | maximize |
| <kbd>Ctrl</kbd>+<kbd>O</kbd> | open (<kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>O</kbd>: in new windows) |
| <kbd>Ctrl</kbd>+<kbd>V</kbd> | open the address or the file on the clipboard |
| <kbd>Ctrl</kbd>+<kbd>N</kbd> | new window |
| <kbd>Q</kbd>, <kbd>Ctrl</kbd>+<kbd>W</kbd>, <kbd>Esc</kbd> | quit |

</details>

<details>
<summary>On a touch screen</summary>

| Gesture | Action |
| --- | --- |
| Tap | show / hide the controls |
| Two taps on the left, on the right, in the middle | seek back, seek on, play / pause |
| Drag left or right | seek |
| Drag up or down | volume |
| Two fingers | zoom and move the picture; one finger moves it while it is enlarged |
| Hold | menu |

</details>

## How it works

```mermaid
flowchart LR
    file[(File)] --> demux[velo-demux<br>MP4, MKV, TS, MPG]
    web((Server)) --> net[velo-net<br>HTTP, HLS, loading ahead] --> demux
    demux --> video[velo-video<br>VA-API, Media Foundation,<br>rav1d, rusty_h264]
    demux --> audio[velo-audio<br>decoders in Rust, cpal]
    video --> render[velo-render<br>wgpu: Vulkan, Direct3D 12]
    demux --> subs[velo-subs<br>text to pictures]
    subs --> render
    audio -- master clock --> app[velo<br>window, interface, timing]
    render --> app
```

The sound card is the clock that pictures follow. The interface is drawn on the
graphics card together with the video, only when something changes: a paused
player uses no processor time. Files are read with Rust parsers and tested
against hundreds of damaged ones.

| Crate | |
| --- | --- |
| [`velo`](crates/velo) | the window, the interface, playback and what the desktop offers |
| [`velo-render`](crates/velo-render) | pictures and interface on the graphics card |
| [`velo-video`](crates/velo-video) | video decoders and the choice between them |
| [`velo-audio`](crates/velo-audio) | audio decoders, output, speed without a change of pitch |
| [`velo-subs`](crates/velo-subs) | subtitles: reading, fonts, drawing |
| [`velo-demux`](crates/velo-demux) | containers |
| [`velo-net`](crates/velo-net) | videos from the web: HTTP, playlists in pieces (HLS), loading ahead, connections that break |
| [`velo-core`](crates/velo-core) | the types they share |

The [design document](docs/design/2026-12-21-velo-design.md) tells why it is built this way.

## Contributing

Bug reports, translations and code are welcome: see [CONTRIBUTING.md](CONTRIBUTING.md).
A new language is one column in [`lang.rs`](crates/velo/src/lang.rs).

## License

[MIT](LICENSE). The interface uses the [Inter](https://rsms.me/inter/) typeface
(OFL 1.1); `vendor/` holds ChromiumOS code (BSD 3-Clause). Releases come with the
licenses of every part.

The film in the pictures is [*Sintel*](https://durian.blender.org), © Blender Foundation,
[CC BY 3.0](https://creativecommons.org/licenses/by/3.0/), cropped.
