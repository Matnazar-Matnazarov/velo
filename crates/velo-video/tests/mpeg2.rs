//! MPEG-2 and MPEG-1 from the file to the picture, on the CPU.

use std::path::{Path, PathBuf};

use velo_core::{Packet, StreamInfo, StreamKind, VideoDecoder, VideoFrame};

const FILES: [&str; 5] = ["mpeg2.vob", "mpeg2.ts", "mpeg2.mkv", "mpeg2.mp4", "mpeg1.mpg"];

fn clip(name: &str) -> Option<PathBuf> {
    let path = Path::new("/var/tmp/velo-fixtures").join(name);
    if !path.exists() {
        eprintln!("skip {name}: fixture missing");
        return None;
    }
    Some(path)
}

fn packets(path: &Path) -> (StreamInfo, Vec<Packet>) {
    let mut d = velo_demux::open(path).unwrap();
    let s = d.streams().iter().find(|s| s.kind == StreamKind::Video).unwrap().clone();
    let mut all = Vec::new();
    while let Some(p) = d.read_packet().unwrap() {
        all.extend(Some(p).filter(|p| p.stream == s.index));
    }
    (s, all)
}

fn decode(d: &mut dyn VideoDecoder, all: &[Packet]) -> Vec<VideoFrame> {
    let mut out = Vec::new();
    for p in all {
        d.send(p).unwrap();
        out.extend(std::iter::from_fn(|| d.receive()));
    }
    d.drain();
    out.extend(std::iter::from_fn(|| d.receive()));
    out
}

/// The samples that are seen, one plane after the other.
fn seen(f: &VideoFrame) -> Vec<u8> {
    let (w, h) = (f.width as usize, f.height as usize);
    let sizes = [(w, h), (w.div_ceil(2), h.div_ceil(2)), (w.div_ceil(2), h.div_ceil(2))];
    let planes = f.planes.iter().zip(f.strides).zip(sizes);
    planes.flat_map(|((p, stride), (w, h))| p.chunks(stride).take(h).flat_map(move |l| &l[..w])).copied().collect()
}

#[test]
fn pictures_are_those_of_another_decoder() {
    for name in FILES {
        let (Some(path), Some(want)) = (clip(name), clip(&format!("{name}.yuv"))) else { return };
        let (stream, all) = packets(&path);
        let mut d = velo_video::open(&stream, velo_video::Mode::Cpu).unwrap();
        let got = decode(&mut *d, &all);
        assert_eq!(got.len(), 100, "{name}");
        assert!(got.windows(2).all(|w| w[1].pts - w[0].pts == 40_000), "{name}: uneven times");
        assert!(got.iter().all(|f| f.interlaced == matches!(name, "mpeg2.vob" | "mpeg2.ts")), "{name}");
        let want = std::fs::read(want).unwrap();
        for (i, (f, want)) in got.iter().zip(want.as_chunks::<{ 352 * 288 * 3 / 2 }>().0).enumerate() {
            // Decoders may round the transform differently, but no more.
            let most = seen(f).iter().zip(want).map(|(a, b)| a.abs_diff(*b)).max();
            assert!(most <= Some(1), "{name}, picture {i}: {most:?}");
        }
    }
}

#[test]
fn seeking_goes_to_the_keyframe_before() {
    for name in FILES {
        let Some(path) = clip(name) else { return };
        let (stream, all) = packets(&path);
        let keys: Vec<i64> = all.iter().filter(|p| p.keyframe).map(|p| p.pts).collect();
        assert!(keys.len() > 5, "{name}: {keys:?}");
        let mut demuxer = velo_demux::open(&path).unwrap();
        let mut d = velo_video::open(&stream, velo_video::Mode::Cpu).unwrap();
        for to in (0..4_000_000).step_by(130_000) {
            let want = *keys.iter().rfind(|k| **k <= to).unwrap_or(&keys[0]);
            demuxer.seek(to).unwrap();
            let first = std::iter::from_fn(|| demuxer.read_packet().unwrap()).find(|p| p.stream == stream.index);
            let first = first.unwrap();
            assert_eq!((first.pts, first.keyframe), (want, true), "{name}: seek to {to}");
            // Nothing that needs what was before it is shown.
            d.reset();
            let rest = std::iter::from_fn(|| demuxer.read_packet().unwrap()).filter(|p| p.stream == stream.index);
            let all: Vec<Packet> = std::iter::once(first).chain(rest.take(5)).collect();
            assert_eq!(decode(&mut *d, &all)[0].pts, want, "{name}: seek to {to}");
        }
    }
}

#[test]
fn damage_is_survived() {
    let mut seed = 7u32;
    let mut random = |n: usize| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as usize % n
    };
    for name in FILES {
        let Some(path) = clip(name) else { return };
        let (stream, all) = packets(&path);
        let mut d = velo_video::open(&stream, velo_video::Mode::Cpu).unwrap();
        for round in 0..6 {
            let mut shown = 0;
            for p in &all[..60] {
                let mut p = p.clone();
                for _ in 0..random(4) * (round + 1) {
                    let at = random(p.data.len());
                    p.data[at] ^= 1 << random(8);
                }
                if random(20) == 0 {
                    p.data.truncate(random(p.data.len()));
                }
                let _ = d.send(&p);
                shown += std::iter::from_fn(|| d.receive()).count();
            }
            assert!(shown > 20, "{name}: only {shown} pictures");
            d.reset();
        }
    }
}
