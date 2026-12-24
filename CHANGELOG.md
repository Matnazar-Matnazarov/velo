# Changelog

Versions follow [Semantic Versioning](https://semver.org).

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

[0.2.0]: https://github.com/Matnazar-Matnazarov/velo/releases/tag/v0.2.0
[0.1.1]: https://github.com/Matnazar-Matnazarov/velo/releases/tag/v0.1.1
[0.1.0]: https://github.com/Matnazar-Matnazarov/velo/releases/tag/v0.1.0
