//! AV1 decoding must match a reference decoder bit for bit.

use std::process::Command;

use velo_core::{PixelFormat, StreamKind};

const CLIP: &str = "/var/tmp/velo-fixtures/av1.mkv";

#[test]
fn av1_matches_ffmpeg_bit_exactly() {
    if !std::path::Path::new(CLIP).exists() {
        eprintln!("skip: fixture missing");
        return;
    }
    let Ok(reference) = Command::new("ffmpeg")
        .args(["-v", "error", "-i", CLIP, "-f", "rawvideo", "-pix_fmt", "yuv420p", "-"])
        .output()
    else {
        eprintln!("skip: ffmpeg not installed");
        return;
    };
    let mut demux = velo_demux::open(std::path::Path::new(CLIP)).unwrap();
    let video = demux.streams().iter().find(|s| s.kind == StreamKind::Video).cloned().unwrap();
    let mut dec = velo_video::open(&video, velo_video::Mode::Cpu).unwrap();
    let mut frames = Vec::new();
    while let Some(p) = demux.read_packet().unwrap() {
        if p.stream != video.index {
            continue;
        }
        dec.send(&p).unwrap();
        while let Some(f) = dec.receive() {
            frames.push(f);
        }
    }
    dec.drain();
    while let Some(f) = dec.receive() {
        frames.push(f);
    }
    let size = (video.width * video.height * 3 / 2) as usize;
    assert_eq!(frames.len(), reference.stdout.len() / size, "frame count");
    for (i, f) in frames.iter().enumerate() {
        assert_eq!(f.format, PixelFormat::I420);
        let want = &reference.stdout[i * size..(i + 1) * size];
        let got: Vec<u8> = f.planes.concat();
        assert!(got == want, "frame {i} differs");
    }
}

/// Without colours, with finer ones, and with twelve bits: whatever it is, it
/// comes out as 4:2:0 with eight or ten.
#[test]
fn unusual_formats_are_shown() {
    for name in ["gray", "gray10le", "yuv420p12le", "yuv422p", "yuv422p10le", "yuv444p", "yuv444p12le"] {
        let clip = format!("/var/tmp/velo-fixtures/av1_{name}.mkv");
        let deep = name.contains('1');
        // ffmpeg would stretch grey to another range on the way to colours.
        let is_grey = name.starts_with("gray");
        let format = if is_grey { name } else if deep { "yuv420p10le" } else { "yuv420p" };
        let reference = Command::new("ffmpeg")
            .args(["-v", "error", "-i", &clip, "-sws_flags", "area+accurate_rnd", "-f", "rawvideo"])
            .args(["-pix_fmt", format, "-"])
            .output();
        let (true, Ok(reference)) = (std::path::Path::new(&clip).exists(), reference) else {
            eprintln!("skip {name}: fixture or ffmpeg missing");
            continue;
        };
        let mut demux = velo_demux::open(clip.as_ref()).unwrap();
        let video = demux.streams().iter().find(|s| s.kind == StreamKind::Video).cloned().unwrap();
        let mut dec = velo_video::open(&video, velo_video::Mode::Cpu).unwrap();
        let mut frames = Vec::new();
        while let Some(p) = demux.read_packet().unwrap() {
            dec.send(&p).unwrap();
            frames.extend(std::iter::from_fn(|| dec.receive()));
        }
        dec.drain();
        frames.extend(std::iter::from_fn(|| dec.receive()));
        let shown = if is_grey { 1 } else { 3 };
        let got: Vec<u8> = frames.iter().flat_map(|f| f.planes[..shown].concat()).collect();
        assert!(!got.is_empty() && got.len() == reference.stdout.len(), "{name}: {} pictures", frames.len());
        let values = |b: &[u8]| -> Vec<f64> {
            if !deep {
                return b.iter().map(|b| *b as f64).collect();
            }
            b.chunks(2).map(|b| u16::from_le_bytes([b[0], b[1]]) as f64 / 4.0).collect()
        };
        if is_grey {
            let colours = frames.iter().flat_map(|f| f.planes[1..].concat()).collect::<Vec<_>>();
            assert!(!colours.is_empty() && values(&colours).iter().all(|c| *c == 128.0), "{name} has colours");
        }
        let (got, want) = (values(&got), values(&reference.stdout));
        let error = got.iter().zip(&want).map(|(a, b)| (a - b).powi(2)).sum::<f64>() / got.len() as f64;
        assert!(error < 1.0, "{name}: differs by {error:.2}");
    }
}
