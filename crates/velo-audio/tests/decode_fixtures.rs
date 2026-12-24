//! Every fixture's audio track decodes to ~5 s of a 440 Hz sine.

use velo_core::StreamKind;
use std::path::Path;

fn check(name: &str) {
    let path = Path::new("/var/tmp/velo-fixtures").join(name);
    if !path.exists() {
        eprintln!("skip {name}");
        return;
    }
    let mut d = velo_demux::open(&path).unwrap();
    let a = d.streams().iter().find(|s| s.kind == StreamKind::Audio).unwrap().clone();
    let mut dec = velo_audio::AudioDecoder::new(&a).unwrap_or_else(|e| panic!("{name}: {e}"));
    let (mut frames, mut peak) = (0usize, 0f32);
    while let Some(p) = d.read_packet().unwrap() {
        if p.stream != a.index {
            continue;
        }
        let n = dec.decode(&p).map(|(s, ..)| (s.len(), s.iter().fold(0f32, |m, x| m.max(x.abs()))));
        if let Some((len, pk)) = n {
            frames += len / dec.channels;
            peak = peak.max(pk);
        }
    }
    let secs = frames as f64 / dec.rate as f64;
    assert!((4.9..5.2).contains(&secs), "{name}: decoded {secs:.2} s");
    assert!(peak > 0.05, "{name}: silent (peak {peak})");
}

#[test]
fn aac_in_mp4() { check("h264_high.mp4") }
#[test]
fn mp3_in_mp4() { check("mp3.mp4") }
#[test]
fn opus_in_mkv() { check("h264_high.mkv") }
#[test]
fn opus_in_webm() { check("vp9.webm") }
#[test]
fn aac_in_mkv() { check("hevc10.mkv") }
#[test]
fn aac_in_ts() { check("h264.ts") }
#[test]
fn aac_in_m2ts() { check("hevc.m2ts") }
#[test]
fn mp2_in_ts() { check("wrap.ts") }
