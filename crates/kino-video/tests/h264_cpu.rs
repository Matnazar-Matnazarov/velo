//! Decodes the fixture clips end to end: demuxer -> CPU decoder.

use kino_core::StreamKind;
use std::path::Path;

fn decode_all(name: &str) -> Option<Vec<i64>> {
    let path = Path::new("/var/tmp/kino-fixtures").join(name);
    if !path.exists() {
        eprintln!("skip {name}: fixture missing");
        return None;
    }
    let mut d = kino_demux::open(&path).unwrap();
    let s = d.streams().iter().find(|s| s.kind == StreamKind::Video).unwrap().clone();
    let mut dec = kino_video::open(&s, kino_video::Mode::Cpu).unwrap();
    let mut pts = Vec::new();
    while let Some(p) = d.read_packet().unwrap() {
        if p.stream == s.index {
            dec.send(&p).unwrap();
            while let Some(f) = dec.receive() {
                assert_eq!((f.width, f.height), (1280, 720));
                pts.push(f.pts);
            }
        }
    }
    dec.drain();
    while let Some(f) = dec.receive() {
        pts.push(f.pts);
    }
    Some(pts)
}

fn check(name: &str) {
    let Some(pts) = decode_all(name) else { return };
    assert_eq!(pts.len(), 150, "{name}: frame count");
    assert!(pts.windows(2).all(|w| w[0] < w[1]), "{name}: frames not in presentation order");
}

#[test]
fn mp4_high_profile_b_frames() { check("h264_high.mp4") }
#[test]
fn mkv_high_profile_b_frames() { check("h264_high.mkv") }
#[test]
fn mp4_baseline() { check("h264_base.mp4") }
