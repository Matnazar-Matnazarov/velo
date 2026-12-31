//! Damaged sound may be silent or noisy, but nothing may crash, hang or give
//! samples that are not numbers.

use std::path::Path;
use std::time::{Duration, Instant};

use velo_core::{Packet, StreamKind};

const CLIPS: [&str; 13] = [
    "h264_high.mp4",
    "mp3.mp4",
    "wrap.ts",
    "surround_aac.mp4",
    "surround_ac3.mkv",
    "surround_eac3.mkv",
    "surround_dts.mkv",
    "surround_truehd.mkv",
    "surround_opus.mkv",
    "surround_vorbis.mkv",
    "surround_flac.mkv",
    "surround_pcm.mkv",
    "surround_pcm.mov",
];

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }
}

fn damage(data: &mut Vec<u8>, r: &mut Random) {
    match r.below(8) {
        0 => data.truncate(r.below(data.len())),
        1 => data.clear(),
        2 => data.iter_mut().for_each(|b| *b = r.below(256) as u8),
        // Most often a few bytes, and the header stays good.
        n => {
            for _ in 0..n {
                let i = r.below(data.len());
                if let Some(b) = data.get_mut(i) {
                    *b = r.below(256) as u8;
                }
            }
        }
    }
}

fn try_clip(name: &str, seeds: u64) {
    let path = Path::new("/var/tmp/velo-fixtures").join(name);
    if !path.exists() {
        eprintln!("skip {name}");
        return;
    }
    let mut d = velo_demux::open(&path).unwrap();
    let a = d.streams().iter().find(|s| s.kind == StreamKind::Audio).unwrap().clone();
    let packets: Vec<Packet> =
        std::iter::from_fn(|| d.read_packet().unwrap()).filter(|p| p.stream == a.index).take(60).collect();
    for seed in 1..=seeds {
        let mut r = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut dec = velo_audio::AudioDecoder::new(&a).unwrap();
        let speakers = 2 + seed as usize % 4 * 2;
        dec.speakers = velo_audio::Speakers::of(speakers);
        for (i, p) in packets.iter().enumerate() {
            let mut p = p.clone();
            // Some whole ones between, for damage to find a working decoder.
            if r.below(3) > 0 {
                damage(&mut p.data, &mut r);
            }
            let start = Instant::now();
            if let Some((s, _, channels, rate)) = dec.decode(&p) {
                assert!([1, 2, speakers].contains(&channels), "{name} seed {seed} packet {i}: {channels} channels");
                assert!(s.len() % channels == 0 && s.iter().all(|s| s.is_finite()), "{name} seed {seed} packet {i}");
                assert!(rate > 0, "{name} seed {seed} packet {i}: no rate");
            }
            assert!(start.elapsed() < Duration::from_secs(2), "{name} seed {seed} packet {i} took {:?}", start.elapsed());
            if r.below(30) == 0 {
                dec.reset();
            }
        }
    }
}

#[test]
fn never_crash_or_hang() {
    let seeds = std::env::var("VELO_DAMAGE_SEEDS").ok().and_then(|s| s.parse().ok()).unwrap_or(40);
    std::thread::scope(|s| {
        let all: Vec<_> = CLIPS.map(|name| (name, s.spawn(move || try_clip(name, seeds)))).into();
        let bad: Vec<&str> = all.into_iter().filter_map(|(name, t)| t.join().is_err().then_some(name)).collect();
        assert!(bad.is_empty(), "{bad:?}");
    });
}
