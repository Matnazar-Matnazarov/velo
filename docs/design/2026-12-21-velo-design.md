# velo — design

> The plan the player was started from. It has grown since: Windows, transport
> streams and more containers came later. See the README for what it does now.

A video player for Linux written in pure Rust. Goal: play anything the
machine can play, never stutter, never show corrupted frames, and use as
little CPU, memory and power as possible. Speed and feel benchmark: Zed.

## Why

VLC and similar players stutter, freeze and show "scratched disc" artifacts
(broken macroblocks after a seek or a lost reference frame), and they use a
lot of memory. velo fixes that by design:

- decode on the GPU when the GPU can, with zero-copy presentation;
- fall back to the CPU per stream, automatically and without a visible glitch;
- never present a frame whose references are missing (no gray/green blocks):
  after a seek or a decode error, wait for the next clean frame instead.

## Goals

1. **Three decode modes, chosen per stream and switchable at runtime**
   - `gpu`: VA-API stateless decode (Rust bitstream parsers, GPU does the
     work). Frames stay on the GPU (DMA-BUF import into Vulkan).
   - `cpu`: pure-Rust software decoders, multi-threaded.
   - `hybrid`: CPU decode, GPU colour conversion/scaling/presentation; also
     used when the GPU lacks a profile (e.g. AV1 on Intel Gen9.5).
   - `auto` (default): `gpu` if the profile is supported, else `hybrid`.
2. **Pure Rust.** No FFmpeg, no libmpv, no GStreamer. The only native
   libraries are the OS driver interfaces that cannot be avoided: libva
   (GPU decode), Vulkan loader, Wayland, PipeWire/ALSA.
3. **Containers:** Matroska/WebM, MP4/MOV.
   **Video:** H.264, HEVC (8/10-bit), VP9, AV1, VP8.
   **Audio:** AAC, Opus, Vorbis, FLAC, MP3, PCM (symphonia).
4. **Smooth playback:** audio is the master clock; video frames are
   presented at their timestamp, late frames are dropped, never queued.
   Decode runs ahead in a small bounded queue (default 4 frames).
5. **Fast UI:** GPU-rendered (wgpu), first frame on screen in < 150 ms,
   controls auto-hide, every action reachable from the keyboard.
6. **Low resources (targets on this machine, 1080p H.264):** < 3 % CPU in
   `gpu` mode, < 120 MB RSS, idle CPU 0 % when paused.

## Non-goals (for now)

- DVD/Blu-ray menus, video editing, encoding.
- Windows/macOS. (Code stays portable where it is free to do so.)

## Anti-goals

- Showing a corrupted frame. A short freeze on the last good frame beats a
  smeared one.
- Busy loops or polling timers while paused or idle.
- A settings maze. Sensible defaults; a few toggles.

## Architecture

```
velo (bin)          window, input, UI overlay, playback state machine
├─ velo-core        Packet, Frame, Timestamp, Clock, Decoder/Demuxer traits
├─ velo-net         HTTP/1.1 over rustls; a file on a server read like one on the disk
├─ velo-demux       Matroska (matroska-demuxer) + MP4 (re_mp4) -> Packets
├─ velo-video       decoders: vaapi (cros-codecs), sw (h264/hevc/vp9/av1)
├─ velo-audio       symphonia decode + cpal output; drives the master clock
├─ velo-subs        SRT, WebVTT, ASS -> pictures; fonts of the system and the file
└─ velo-render      wgpu: YUV->RGB shader (BT.601/709/2020, limited/full),
                    scaling, OSD/text (glyphon)
```

Threads: demux (1) → video decode (1 + decoder's own pool) and audio decode
(1) via bounded channels; render on the main thread, woken by the frame
scheduler (no fixed-rate redraw).

## Decided by the user

- Pure Rust; GPU, CPU and hybrid modes; best performance and design.
- GitHub repository created with `gh`.

## Builder's calls (can be revisited)

- Name `velo`; repository private at first.
- wgpu + winit with a custom minimal UI, not GPUI: GPUI cannot yet take
  an external GPU texture without a copy, so zero-copy video would be lost.
- First milestone: local file, H.264/HEVC/VP9 via VA-API with CPU fallback,
  audio, A/V sync, seek, fullscreen, volume.
- Build artifacts in `/var/tmp/velo-target` (the /home partition is ~88 % full).

## Milestones

1. Core types, demux (MKV/MP4), CPU decode H.264, wgpu render — first image.
2. Audio + master clock + A/V sync, pause/seek/volume, OSD.
3. VA-API decode (H.264/HEVC/VP9), auto mode, clean-frame guard on seek.
4. AV1 (rav1d), 10-bit/HDR tone-mapping, subtitles (SRT/ASS basic).
5. Zero-copy DMA-BUF path, playlist, resume position, DMS bar integration.
