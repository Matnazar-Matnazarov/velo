# kino

A video player for Linux in pure Rust: GPU decode (VA-API) when the hardware
can, pure-Rust CPU decoders when it cannot, GPU-rendered UI. No FFmpeg.

Status: early development. See [the design](docs/design/2026-12-21-kino-design.md).

## Build

```sh
cargo build --release
```

Tests use short clips made by `scripts/make-fixtures.sh` (needs ffmpeg, test-time only).
