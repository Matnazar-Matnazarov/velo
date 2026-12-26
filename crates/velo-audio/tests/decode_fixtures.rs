//! Every fixture's audio track decodes to ~5 s of a 440 Hz sine.

use velo_core::StreamKind;
use std::path::Path;

fn check(name: &str) {
    let path = Path::new("/var/tmp/velo-fixtures").join(name);
    if !path.exists() {
        eprintln!("skip {name}");
        return;
    }
    check_file(&path, name);
}

fn check_file(path: &Path, name: &str) {
    let mut d = velo_demux::open(path).unwrap();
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

/// Some files do not describe their AAC, which was taken for a kind that
/// cannot be played: the film had no sound.
#[test]
fn aac_that_is_not_described() {
    let path = Path::new("/var/tmp/velo-fixtures/h264_high.mp4");
    let Ok(mut bytes) = std::fs::read(path) else {
        return eprintln!("skip: fixture missing");
    };
    let esds = bytes.windows(4).position(|w| w == b"esds").unwrap();
    let config = esds + bytes[esds..].windows(4).position(|w| w == [5, 0x80, 0x80, 0x80]).unwrap();
    // A descriptor of another kind, which is skipped.
    bytes[config] = 0x13;
    let copy = std::env::temp_dir().join(format!("velo-esds-{}.mp4", std::process::id()));
    std::fs::write(&copy, bytes).unwrap();
    let checked = std::panic::catch_unwind(|| check_file(&copy, "AAC that is not described"));
    std::fs::remove_file(&copy).unwrap();
    checked.unwrap();
}
