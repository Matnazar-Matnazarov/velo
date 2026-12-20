# Vendored crates

- `cros-libva` 0.0.12: VP9 encoder parameter struct initialised with
  `..zeroed()` so it builds against libva >= 2.23 (new fields). Drop once
  cros-codecs moves to a fixed release.
- `cros-codecs` 0.0.6: GBM frame allocation falls back to a linear buffer
  when the ChromeOS-only `GBM_BO_USE_HW_VIDEO_DECODER` flag is rejected
  (desktop Mesa). Test data removed.
  Also: `VaapiDecodedHandle::surface` made public for vaGetImage readback.
- `cros-libva`: `Surface::export_prime_layers` can export one DMA-BUF layer per plane.
