# Changelog

Versions follow [Semantic Versioning](https://semver.org).

## [Unreleased]

- Arch Linux: every release is now a repository for pacman, so `pacman -Syu` and
  `yay` install Velo and keep it up to date without the AUR. See the README
- The recipes for building the Arch package were still those of 0.3.0, and asked
  for `gcc-libs`, which Arch is about to remove

## [0.4.0] - 2027-01-01

- One line in a terminal installs Velo or updates it, on Linux and on Windows:
  see the README. It needs no root, checks what it has loaded, and goes on where
  it stopped when the network breaks off
- Videos from the web: Ctrl+V opens the address on the clipboard, and
  `velo https://...` in a terminal. They play while they load, a jump asks only
  for the part it needs, and a connection that breaks off is taken up again
- Live television and films in pieces (HLS, addresses that end in `.m3u8`): the
  quality follows the network without a break in the picture, and a little back
  or forth is there at once, without loading it again
- HDR videos (HDR10 and HLG) and those with BT.2020 colours look right on an
  ordinary screen: highlights keep their shape and hues stay what they are.
  Before, they were pale and grey. Screenshots and the pictures over the seek
  bar are done the same way
- Pictures are sharper in a window larger than the video, and fine detail no
  longer flickers in a smaller one. Colours sit exactly on what they belong to
- Colours follow what the video or the file says instead of being guessed from
  its height, and videos with the full range of brightness are no longer too
  dark in the shadows and too bright in the lights
- On Linux the graphics card decodes AV1 too, where it can, with the film grain
- AV1 in black and white, with twelve bits or with finer colours (4:2:2, 4:4:4)
  is shown. Before, the picture stayed black or came out too bright
- VP9 on Linux no longer stutters where a video shows a picture that was decoded
  long before: it came with the wrong time
- A damaged HEVC file can no longer make the program hang, and damage in VP9 no
  longer ends the video: it goes on with the next keyframe
- AV1 on the CPU decodes up to half as fast again: its threads no longer wait
  for each other after every picture
- Picture and sound stay together however long a video plays. Where the sound
  card did not take the rate of the file, they drifted apart by about two
  seconds an hour; that sound is also clearer now
- A pause in the sound of a file is silence, not a jump of the picture, and
  sound that starts later than the picture is waited for
- On a computer too slow for a video the sound no longer breaks up: pictures are
  left out instead, and the rest stay on time
- When headphones are pulled out or the sound server starts again, the video
  goes on and so does the sound, on the device that is there then. Before, the
  picture stood still
- When the graphics driver crashes or is updated, the video goes on at the same
  place instead of the program ending or the picture standing still
- A video that was watched before starts right where it was left, without
  showing its beginning first
- Keeping the pitch at speeds other than 1x takes a twentieth of the processor
  time it did
- MKV and WebM files that were cut off, as by a stopped download, play as far
  as they go; before, they did not open at all. Behind a damaged place playback
  goes on with the next keyframe instead of ending there
- Seeking in many H.264 films no longer makes the graphics card give up. Before,
  the processor had to decode the rest of the film
- Seeking in MKV and WebM lands on the nearest keyframe at once, also in
  recordings without an index, and those of browsers now have a length
- After a seek the subtitles inside a video are there at once, also those that
  began before the place it went to
- Touch screens: a tap shows the controls, two taps jump back or on, a drag
  across seeks, one up or down changes the volume, two fingers zoom and holding
  still opens the menu
- MPEG-2 and MPEG-1 video plays: `.mpg` and `.vob` files, DVDs without copy
  protection, and recordings of television in `.ts`, MKV, MP4 and MOV
- Interlaced video is shown without combs on what moves, and keeps every line
  of what does not. The graphics card does this, for pictures that need it only
- Surround sound uses every speaker of a 5.1 or 7.1 system instead of being
  mixed down to two
- Dolby TrueHD plays, without losing a bit, in MKV, MP4 and `.m2ts`
- Chapters of MP4 and MOV files are shown
- An MP4 file with a place that cannot be read goes on behind it
- Subtitles that are pictures are shown: those of Blu-rays (PGS), of DVDs
  (VobSub) and of European television (DVB), inside the video and as `.sup` and
  `.idx` files next to it. They are as sharp as the window allows, follow the
  size you set and make room for the controls
- Films copied from a DVD know the languages of their sound and subtitles, when
  the `.IFO` file is still next to them
- SubStation subtitles (`.ass`, `.ssa`, and inside MKV) look as they were made:
  fonts, colours, outlines, places, turning, movement, fading, drawn shapes and
  karaoke. The fonts come from the video itself or from the system
- Subtitles in SRT and WebVTT keep their italics, bold and colours, and letters
  that the font of Velo lacks, as those of Chinese, come from the
  fonts of the system
- Subtitles in a `Subs` folder next to the video are found
- Subtitles in Windows-1251 and UTF-16 are readable, lines that are on at the
  same time are all shown, and "I <3 you" keeps its end
- Shortcuts work on a Cyrillic keyboard layout, and holding a key that switches
  something, such as `F`, no longer makes it flicker
- Several windows no longer undo each other's settings, positions and recent
  videos
- A video opened from a terminal by its name alone is found again among the
  recent ones, and the desktop shows the right address of files with spaces or
  other special characters in their names
- Plays MP4 and MKV files whose header lacks the parameter sets of H.264 or
  HEVC, as when a stream was saved as it came: they are taken from the
  pictures. Before, such a file "failed to fill whole buffer". `avc3` tracks
  play for the same reason
- Sound is no longer missing from MP4 files that do not describe their AAC
- A damaged track or title in an MP4 file no longer keeps the rest from playing
- A file that is damaged beyond that, or has no video in it, says so in plain
  words

## [0.3.0] - 2026-12-25

- The menu of the right mouse button does things itself: speed, repeat, audio
  and subtitle tracks, aspect and turning open beside it, with a tick on what
  is on. Before, these items only opened the settings
- The picture turns left as well as right, upside down, and can be mirrored:
  `T`, `Shift+T`, `E`, `Shift+E`, the menu or the settings
- Pictures over the seek bar turn with the film, and those of upright and 4:3
  videos show all of it instead of a slice
- About a fifth less processor time while playing, and a third of it while
  paused

## [0.2.0] - 2026-12-25

- Plays AC-3, E-AC-3 and DTS sound (of DTS-HD the DTS core) in MKV, MP4 and
  transport streams, and uncompressed (PCM) sound in MKV, MP4 and MOV
- AAC with more than two channels and FLAC in MKV are no longer silent
- HE-AAC plays with its upper half and in stereo, not muffled
- Every channel of surround sound is heard on its own side; before, Opus had
  speech on the right, and 7.1 lost channels
- Sound of MP4 files starts together with the picture, 20 to 50 ms earlier than
  before
- A damaged MP4 file that made Velo close is refused with a message
- Building needs Rust 1.95

## [0.1.1] - 2026-12-25

- MP4 films with MP3 sound are no longer silent
- A video whose sound cannot be played says why

## [0.1.0] - 2026-12-24

The first public version.

- Plays H.264, HEVC, VP8, VP9 and AV1 in MP4, MOV, MKV, WebM and transport streams
- Linux: decodes with VA-API and shows pictures without copying them
- Windows: decodes with Media Foundation, draws with Direct3D 12
- Pictures over the seek bar, chapters, frame stepping, A-B repeat
- Audio and subtitle tracks, SRT and WebVTT files
- Speed from 0.25× to 3× with the pitch kept, volume up to 200 %
- Playlist of the folder, start screen with recent videos, resuming
- Interface in English, Uzbek and Russian

[0.3.0]: https://github.com/Matnazar-Matnazarov/velo/releases/tag/v0.3.0
[0.2.0]: https://github.com/Matnazar-Matnazarov/velo/releases/tag/v0.2.0
[0.1.1]: https://github.com/Matnazar-Matnazarov/velo/releases/tag/v0.1.1
[0.1.0]: https://github.com/Matnazar-Matnazarov/velo/releases/tag/v0.1.0
