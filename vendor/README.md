# Vendored crates

`cros-libva` and `cros-codecs` come from ChromiumOS under the BSD 3-Clause
license, `pulseaudio` from Colin Marc under the MIT license (`LICENSE` in each
folder). They are changed here as listed below.

- `cros-libva` 0.0.12: VP9 encoder parameter struct initialised with
  `..zeroed()` so it builds against libva >= 2.23 (new fields). Drop once
  cros-codecs moves to a fixed release.
- `cros-codecs` 0.0.6: GBM frame allocation falls back to a linear buffer
  when the ChromeOS-only `GBM_BO_USE_HW_VIDEO_DECODER` flag is rejected
  (desktop Mesa).
  Also: `VaapiDecodedHandle::surface` made public for vaGetImage readback.
- `cros-libva`: `Surface::export_prime_layers` can export one DMA-BUF layer per plane.
- `cros-codecs`: VA config uses the stream's RT format; 10-bit 4:2:0 streams are reported as `DecodedFormat::I010` (P010 surfaces).
- `cros-libva`: `SurfacePool` / `Display::pooled_surface`, so decode surfaces
  are reused instead of created and destroyed for every picture.
- `cros-codecs`: HEVC scaling list reference checked (a damaged stream panicked).
- `pulseaudio` 0.3.2: reads in steps of 16 KiB. It cleared 2 MiB on each of its
  40 wakeups a second, which was more work than decoding the sound.
- `pulseaudio`: a stream that the server ends, as when its device goes away, is
  dropped. Whoever waited for its end did so for ever, and closing it hung.
- `cros-codecs`: H.264 pictures that a memory management command names but that
  are not there are passed over. After a seek to a keyframe that is not an IDR
  picture this is normal, and it was an error that ended decoding there.
- `cros-codecs`: start codes of H.264 and HEVC are searched for with `memchr`
  instead of byte by byte.
- `cros-codecs`, AV1, compared call by call with what ffmpeg tells the driver:
  - film grain: the picture with the grain gets a surface of its own, and later
    pictures refer to the one without;
  - a frame is submitted with its last tile. When its header and its tiles came
    apart, the next header was read with the state from before the frame;
  - global motion: a term was missing in the coding of its parameters, the last
    reference had none of its defaults, and whether they are valid was computed
    in too few bits;
  - the size to render at no longer makes a new context for every picture, and
    pictures may be smaller than the largest of the sequence;
  - streams without order hints, and OBUs without their size, are read;
  - after a keyframe that is shown there are no references;
  - black and white is refused, for the CPU to decode.
- `cros-codecs`: a VA config is made for whichever profile the driver has. Mesa
  without H.264 ended the program.
- `cros-codecs`: damaged AV1 and VP9 is an error where it was a panic, and a HEVC
  slice without a single reference no longer loops for ever.
