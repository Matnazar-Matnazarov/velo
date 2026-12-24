# Vendored crates

Both come from ChromiumOS under the BSD 3-Clause license (`LICENSE` in each
folder) and are changed here as listed below.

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
