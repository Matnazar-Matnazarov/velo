//! AV1 decoding must match a reference decoder bit for bit.

use std::process::Command;

use kino_core::{Demuxer, PixelFormat, StreamKind};

const CLIP: &str = "/var/tmp/kino-fixtures/av1.mkv";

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
    let mut demux = kino_demux::open(std::path::Path::new(CLIP)).unwrap();
    let video = demux.streams().iter().find(|s| s.kind == StreamKind::Video).cloned().unwrap();
    let mut dec = kino_video::open(&video, kino_video::Mode::Cpu).unwrap();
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
