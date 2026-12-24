//! Every way of writing 5.1 puts each channel on the right side. The clips
//! have a tone of its own in every channel, see `scripts/make-fixtures.sh`.

use std::f64::consts::TAU;
use std::path::Path;

use velo_core::StreamKind;

/// Strength of a tone in one of two channels, away from the ends of the clip.
fn tone(s: &[f32], side: usize, rate: u32, hz: f64) -> f64 {
    let n = s.len() / 2;
    let range = n / 4..n / 4 + rate as usize;
    let (x, y) = range.clone().fold((0.0, 0.0), |(x, y), i| {
        let (v, w) = (s[i * 2 + side] as f64, i as f64 / rate as f64 * TAU * hz);
        (x + v * w.cos(), y + v * w.sin())
    });
    (x * x + y * y).sqrt() * 2.0 / range.len() as f64
}

fn check(name: &str) {
    let path = Path::new("/var/tmp/velo-fixtures").join(name);
    if !path.exists() {
        eprintln!("skip {name}");
        return;
    }
    let mut d = velo_demux::open(&path).unwrap();
    let a = d.streams().iter().find(|s| s.kind == StreamKind::Audio).unwrap().clone();
    assert_eq!((a.sample_rate, a.channels), (48000, 6), "{name}: {a:?}");
    let mut dec = velo_audio::AudioDecoder::new(&a).unwrap_or_else(|e| panic!("{name}: {e}"));
    let mut all = Vec::new();
    while let Some(p) = d.read_packet().unwrap() {
        if let Some((s, _, channels, rate)) = dec.decode(&p) {
            assert_eq!((channels, rate), (2, 48000), "{name}");
            all.extend_from_slice(s);
        }
    }
    let secs = all.len() as f64 / 2.0 / 48000.0;
    assert!((4.9..5.1).contains(&secs), "{name}: {secs} s");
    // The tones are 0.3 strong; everything is made quieter to leave room.
    let (front, side) = (0.3 / 1.707, 0.3 * 0.707 / 1.707);
    let expected = [
        ("left", 300.0, front, 0.0),
        ("right", 600.0, 0.0, front),
        ("centre", 900.0, side, side),
        ("low effects", 60.0, 0.0, 0.0),
        ("back left", 1500.0, side, 0.0),
        ("back right", 1800.0, 0.0, side),
    ];
    for (channel, hz, left, right) in expected {
        let got = (tone(&all, 0, 48000, hz), tone(&all, 1, 48000, hz));
        let near = |a: f64, b: f64| (a - b).abs() < 0.012;
        assert!(near(got.0, left) && near(got.1, right), "{name}: {channel} is {got:.3?}, not {:.3?}", (left, right));
    }
}

macro_rules! clips {
    ($($test:ident $file:literal)*) => { $(#[test] fn $test() { check($file) })* };
}

clips! {
    aac "surround_aac.mp4"
    ac3_mkv "surround_ac3.mkv"
    ac3_mp4 "surround_ac3.mp4"
    ac3_ts "surround_ac3.ts"
    eac3_mkv "surround_eac3.mkv"
    eac3_mp4 "surround_eac3.mp4"
    eac3_ts "surround_eac3.ts"
    dts_mkv "surround_dts.mkv"
    dts_ts "surround_dts.ts"
    opus_mkv "surround_opus.mkv"
    opus_mp4 "surround_opus.mp4"
    vorbis "surround_vorbis.mkv"
    flac_mkv "surround_flac.mkv"
    flac_mp4 "surround_flac.mp4"
    pcm_mkv "surround_pcm.mkv"
    pcm_mov "surround_pcm.mov"
}
