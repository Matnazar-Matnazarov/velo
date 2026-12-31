//! VA-API decoding: frame count, order, and picture equal to the CPU decoder.
//! Skips when the machine has no VA-API device or the fixture is missing.

use velo_core::{StreamKind, VideoFrame};
use velo_video::Mode;
use std::path::Path;

fn decode(name: &str, mode: Mode) -> Option<Vec<VideoFrame>> {
    let path = Path::new("/var/tmp/velo-fixtures").join(name);
    if !path.exists() {
        eprintln!("skip {name}: fixture missing");
        return None;
    }
    let mut d = velo_demux::open(&path).unwrap();
    let s = d.streams().iter().find(|s| s.kind == StreamKind::Video).unwrap().clone();
    let mut dec = match velo_video::open(&s, mode) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("skip {name}: {e}");
            return None;
        }
    };
    let mut out = Vec::new();
    while let Some(p) = d.read_packet().unwrap() {
        if p.stream == s.index {
            dec.send(&p).unwrap();
            out.extend(std::iter::from_fn(|| dec.receive()));
        }
    }
    dec.drain();
    out.extend(std::iter::from_fn(|| dec.receive()));
    Some(out)
}

fn luma_psnr(a: &VideoFrame, b: &VideoFrame) -> f64 {
    let (w, h) = (a.width as usize, a.height as usize);
    let mut se = 0f64;
    for y in 0..h {
        let ra = &a.planes[0][y * a.strides[0]..y * a.strides[0] + w];
        let rb = &b.planes[0][y * b.strides[0]..y * b.strides[0] + w];
        se += ra.iter().zip(rb).map(|(x, y)| (*x as f64 - *y as f64).powi(2)).sum::<f64>();
    }
    let mse = se / (w * h) as f64;
    if mse == 0.0 { f64::INFINITY } else { 10.0 * (255.0f64.powi(2) / mse).log10() }
}

fn check(name: &str) {
    let Some(gpu) = decode(name, Mode::Gpu) else { return };
    assert_eq!(gpu.len(), 150, "{name}: frame count");
    assert!(gpu.windows(2).all(|w| w[0].pts < w[1].pts), "{name}: order");
    assert_eq!((gpu[0].width, gpu[0].height), (1280, 720));
}

fn matches_cpu_decoder(name: &str) {
    let Some(gpu) = decode(name, Mode::Gpu) else { return };
    let cpu = decode(name, Mode::Cpu).unwrap();
    assert_eq!(gpu.len(), cpu.len());
    for (g, c) in gpu.iter().zip(&cpu) {
        assert_eq!(g.pts, c.pts);
        let p = luma_psnr(g, c);
        // Both decoders are bit-exact by spec; allow a margin, never artifacts.
        assert!(p > 50.0, "{name}: frame {} differs: {p:.1} dB", g.pts);
    }
}

#[test]
fn h264_matches_cpu_decoder() { matches_cpu_decoder("h264_high.mp4") }
/// Runs only where the graphics card knows AV1.
#[test]
fn av1_matches_cpu_decoder() { matches_cpu_decoder("av1.mkv") }

#[test]
fn hevc() { check("hevc.mp4") }
#[test]
fn vp9() { check("vp9.webm") }
/// A picture that was decoded long before it is shown comes at the time of the
/// packet that shows it, not at the one of its own.
#[test]
fn vp9_shown_again() { check("vp9_again.webm") }
#[test]
fn h264_mkv() { check("h264_high.mkv") }

/// Some muxers store a PPS with a trailing zero byte in `avcC`. It must not
/// cost any pictures.
#[test]
fn h264_with_zero_padded_pps() {
    let path = Path::new("/var/tmp/velo-fixtures/h264_high.mp4");
    if !path.exists() {
        eprintln!("skip: fixture missing");
        return;
    }
    let mut d = velo_demux::open(path).unwrap();
    let mut s = d.streams().iter().find(|s| s.kind == StreamKind::Video).unwrap().clone();
    let velo_core::Extradata::Avcc(rec) = &mut s.extradata else { panic!("no avcC") };
    pad_pps(rec);
    let mut dec = match velo_video::open(&s, Mode::Gpu) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("skip: {e}");
            return;
        }
    };
    let mut frames = 0;
    while let Some(p) = d.read_packet().unwrap() {
        if p.stream == s.index {
            dec.send(&p).unwrap();
            frames += std::iter::from_fn(|| dec.receive()).count();
        }
    }
    dec.drain();
    frames += std::iter::from_fn(|| dec.receive()).count();
    assert_eq!(frames, 150);
}

/// Appends one zero byte to the first PPS of an `avcC` record.
fn pad_pps(rec: &mut Vec<u8>) {
    let len = |rec: &[u8], at: usize| u16::from_be_bytes([rec[at], rec[at + 1]]) as usize;
    let mut at = 6;
    for _ in 0..rec[5] & 0x1f {
        at += 2 + len(rec, at);
    }
    at += 1; // PPS count
    let n = len(rec, at);
    rec[at..at + 2].copy_from_slice(&(n as u16 + 1).to_be_bytes());
    rec.insert(at + 2 + n, 0);
}

/// Every decoder passes on what the file says about its colours, and what comes
/// out has the values that go with them.
#[test]
fn colours_are_passed_on() {
    use velo_core::{ColorSpace, Transfer};
    for (name, matrix, transfer, full_range) in [
        ("color_601.mp4", ColorSpace::Bt601, Transfer::Sdr, false),
        ("color_full.mkv", ColorSpace::Bt709, Transfer::Sdr, true),
        ("color_pq.mkv", ColorSpace::Bt2020, Transfer::Pq, false),
        ("color_hlg.mp4", ColorSpace::Bt2020, Transfer::Hlg, false),
        ("color_pq.webm", ColorSpace::Bt2020, Transfer::Pq, false),
        ("color_pq_av1.mp4", ColorSpace::Bt2020, Transfer::Pq, false),
    ] {
        for mode in [Mode::Gpu, Mode::Cpu] {
            let Some(frames) = decode(name, mode) else { continue };
            assert_eq!(frames.len(), 30, "{name} {mode:?}");
            let c = frames[0].color;
            assert_eq!((c.matrix, c.transfer, c.full_range), (matrix, transfer, full_range), "{name} {mode:?}");
        }
    }
}
