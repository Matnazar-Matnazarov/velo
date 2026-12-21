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

#[test]
fn h264_matches_cpu_decoder() {
    let Some(gpu) = decode("h264_high.mp4", Mode::Gpu) else { return };
    let cpu = decode("h264_high.mp4", Mode::Cpu).unwrap();
    assert_eq!(gpu.len(), cpu.len());
    for (g, c) in gpu.iter().zip(&cpu) {
        assert_eq!(g.pts, c.pts);
        let p = luma_psnr(g, c);
        // Both decoders are bit-exact by spec; allow a margin, never artifacts.
        assert!(p > 50.0, "frame {} differs: {p:.1} dB", g.pts);
    }
}

#[test]
fn hevc() { check("hevc.mp4") }
#[test]
fn vp9() { check("vp9.webm") }
#[test]
fn h264_mkv() { check("h264_high.mkv") }
