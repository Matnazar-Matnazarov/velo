//! Every way of writing 5.1 puts each channel on the right side. The clips
//! have a tone of its own in every channel, see `scripts/make-fixtures.sh`.

use std::f64::consts::TAU;
use std::path::Path;

use velo_audio::Speakers;
use velo_core::StreamKind;

/// Strength of a tone in one of `channels`, away from the ends of the clip.
fn tone(s: &[f32], channels: usize, channel: usize, hz: f64) -> f64 {
    let rate = 48_000;
    let n = s.len() / channels;
    let range = n / 4..n / 4 + rate as usize;
    let (x, y) = range.clone().fold((0.0, 0.0), |(x, y), i| {
        let (v, w) = (s[i * channels + channel] as f64, i as f64 / rate as f64 * TAU * hz);
        (x + v * w.cos(), y + v * w.sin())
    });
    (x * x + y * y).sqrt() * 2.0 / range.len() as f64
}

/// All the sound of a clip, mixed for `speakers`.
fn heard(name: &str, speakers: usize) -> Option<Vec<f32>> {
    let path = Path::new("/var/tmp/velo-fixtures").join(name);
    if !path.exists() {
        eprintln!("skip {name}");
        return None;
    }
    let mut d = velo_demux::open(&path).unwrap();
    let a = d.streams().iter().find(|s| s.kind == StreamKind::Audio).unwrap().clone();
    assert_eq!((a.sample_rate, a.channels), (48000, 6), "{name}: {a:?}");
    let mut dec = velo_audio::AudioDecoder::new(&a).unwrap_or_else(|e| panic!("{name}: {e}"));
    dec.speakers = Speakers::of(speakers);
    let mut all = Vec::new();
    while let Some(p) = d.read_packet().unwrap() {
        if let Some((s, _, channels, rate)) = dec.decode(&p) {
            assert_eq!((channels, rate), (speakers, 48000), "{name}");
            all.extend_from_slice(s);
        }
    }
    let secs = all.len() as f64 / speakers as f64 / 48000.0;
    assert!((4.9..5.1).contains(&secs), "{name}: {secs} s");
    Some(all)
}

fn check(name: &str) {
    let Some(all) = heard(name, 2) else { return };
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
        let got = (tone(&all, 2, 0, hz), tone(&all, 2, 1, hz));
        let near = |a: f64, b: f64| (a - b).abs() < 0.012;
        assert!(near(got.0, left) && near(got.1, right), "{name}: {channel} is {got:.3?}, not {:.3?}", (left, right));
    }
    // With a speaker for every channel each of them is heard from its own.
    let all = heard(name, 6).unwrap();
    for (speaker, (channel, hz, ..)) in expected.into_iter().enumerate() {
        for s in 0..6 {
            let (got, want) = (tone(&all, 6, s, hz), if s == speaker { 0.3 } else { 0.0 });
            // How strong low effects are in DTS and Vorbis is up to who wrote
            // them: ffmpeg 6 makes 0.10 of these 0.3, ffmpeg 9 makes 0.22.
            let near = if (s, speaker) == (3, 3) { 0.21 } else { 0.02 };
            assert!((got - want).abs() < near, "{name}: {channel} is {got:.3} strong in speaker {s}");
        }
    }
}

/// Every sample comes back as it was, up to the last of 24 bits.
#[test]
fn truehd_loses_nothing() {
    let (Some(got), Some(want)) = (heard("surround_truehd.mkv", 6), heard("surround_pcm.mkv", 6)) else { return };
    let worst = got.iter().zip(&want).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
    assert!(got.len() >= want.len() - 6 * 160 && worst < 2.0 / 8_388_608.0, "{worst}");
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
    truehd_mkv "surround_truehd.mkv"
    truehd_mp4 "surround_truehd.mp4"
    truehd_m2ts "surround_truehd.m2ts"
    opus_mkv "surround_opus.mkv"
    opus_mp4 "surround_opus.mp4"
    vorbis "surround_vorbis.mkv"
    flac_mkv "surround_flac.mkv"
    flac_mp4 "surround_flac.mp4"
    pcm_mkv "surround_pcm.mkv"
    pcm_mov "surround_pcm.mov"
}
