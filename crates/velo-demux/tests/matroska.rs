//! Matroska files that were cut off or damaged, or have no index. They are made
//! from the clips of `scripts/make-fixtures.sh` (skipped if absent).

use std::path::{Path, PathBuf};

use velo_core::{Demuxer, Packet, StreamKind};

const DIR: &str = "/var/tmp/velo-fixtures";

/// Opens `name` as `change` leaves it; the file is gone when it is open.
fn open(name: &str, change: impl FnOnce(&mut Vec<u8>)) -> Option<Box<dyn Demuxer>> {
    let Ok(mut bytes) = std::fs::read(Path::new(DIR).join(name)) else {
        eprintln!("skip {name}: fixture missing");
        return None;
    };
    change(&mut bytes);
    let thread = std::thread::current();
    let own = format!("velo-{}-{}-{name}", std::process::id(), thread.name().unwrap_or_default().replace(':', "_"));
    let path: PathBuf = std::env::temp_dir().join(own);
    std::fs::write(&path, bytes).unwrap();
    let opened = velo_demux::open(&path);
    std::fs::remove_file(&path).unwrap();
    Some(opened.unwrap())
}

fn video(d: &dyn Demuxer) -> usize {
    d.streams().iter().find(|s| s.kind == StreamKind::Video).unwrap().index
}

fn pictures(d: &mut dyn Demuxer) -> Vec<Packet> {
    let v = video(d);
    std::iter::from_fn(|| d.read_packet().unwrap()).filter(|p| p.stream == v).collect()
}

/// The last place of `mark` in `b`.
fn last(b: &[u8], mark: &[u8]) -> usize {
    b.windows(mark.len()).rposition(|w| w == mark).unwrap()
}

const CUES: [u8; 4] = [0x1c, 0x53, 0xbb, 0x6b];

/// Keyframes of these clips are a second apart.
fn seeks_to_every_keyframe(d: &mut dyn Demuxer, keyframes: i64) {
    let v = video(d);
    for to in (0..5_000_000).step_by(130_000).chain([1_000_000, 3_000_000, 60_000_000]) {
        let at = d.seek(to).unwrap();
        assert_eq!(at, (to / 1_000_000).min(keyframes - 1) * 1_000_000, "seek to {to}");
        let mut before = Vec::new();
        let first = loop {
            let p = d.read_packet().unwrap().unwrap();
            if p.stream == v {
                break p;
            }
            if d.streams()[p.stream].kind == StreamKind::Audio {
                before.push(p.pts);
            }
        };
        assert!(first.keyframe && first.pts == at, "seek to {to}: {}", first.pts);
        assert!(before.iter().all(|t| (at - 100_000..at + 1_000_000).contains(t)), "seek to {to}: sound at {before:?}");
    }
}

#[test]
fn the_index_is_used() {
    for name in ["h264_high.mkv", "tracks.mkv", "av1.mkv"] {
        let Some(mut d) = open(name, |_| ()) else { return };
        assert_eq!(d.keyframes(), [0, 1_000_000, 2_000_000, 3_000_000, 4_000_000], "{name}");
        seeks_to_every_keyframe(&mut *d, 5);
    }
}

#[test]
fn seeks_without_an_index() {
    let Some(mut d) = open("h264_high.mkv", |b| {
        let at = last(b, &CUES);
        b.truncate(at);
    }) else {
        return;
    };
    assert!(d.keyframes().is_empty());
    seeks_to_every_keyframe(&mut *d, 5);
}

/// The packets are those of the MP4 file the clip was made from.
#[test]
fn same_pictures_as_in_mp4() {
    let (Some(mut mkv), Some(mut mp4)) = (open("h264_high.mkv", |_| ()), open("h264_high.mp4", |_| ())) else { return };
    let (a, b) = (pictures(&mut *mkv), pictures(&mut *mp4));
    assert_eq!(a.len(), b.len());
    for (a, b) in a.iter().zip(&b) {
        assert!((a.pts - b.pts).abs() <= 1000, "{} {}", a.pts, b.pts);
        assert!(a.keyframe == b.keyframe && a.data == b.data, "picture at {}", a.pts);
    }
}

/// As when a download was stopped: the index at the end is missing.
#[test]
fn a_file_that_was_cut_off_plays() {
    for name in ["h264_high.mkv", "vp9.webm"] {
        let Some(mut d) = open(name, |b| b.truncate(b.len() * 6 / 10)) else { return };
        let all = pictures(&mut *d);
        assert!((80..100).contains(&all.len()), "{name}: {} pictures", all.len());
        seeks_to_every_keyframe(&mut *d, 3);
    }
}

#[test]
fn playback_goes_on_behind_damage() {
    for noise in [false, true] {
        let Some(mut d) = open("h264_high.mkv", |b| {
            let from = b.len() * 4 / 10;
            for (i, b) in b[from..from + 60_000].iter_mut().enumerate() {
                *b = if noise { ((i * 7919) >> 3) as u8 } else { 0 };
            }
        }) else {
            return;
        };
        let all = pictures(&mut *d);
        assert!((100..150).contains(&all.len()), "{} pictures", all.len());
        assert!(all.iter().map(|p| p.pts).max() > Some(4_900_000));
        let gap = all.windows(2).position(|w| w[1].pts - w[0].pts > 500_000).unwrap();
        assert!(all[gap + 1].keyframe, "pictures go on with one that can be decoded");
    }
}

/// Words that are on the screen at the place of a seek were often written into
/// the file before the keyframe there.
#[test]
fn subtitles_that_began_before_a_seek_are_read() {
    let whole = |_: &mut Vec<u8>| ();
    let without_index = |b: &mut Vec<u8>| {
        let at = last(b, &CUES);
        b.truncate(at);
    };
    type Change<'a> = (&'a str, &'a dyn Fn(&mut Vec<u8>));
    let changes: [Change; 3] = [("tracks.mkv", &whole), ("tracks.mkv", &without_index), ("tracks.mp4", &whole)];
    for (name, change) in changes {
        let Some(mut d) = open(name, change) else { return };
        let v = video(&*d);
        let text = d.streams().iter().find(|s| s.kind == StreamKind::Subtitle).unwrap().index;
        // The words are there from 0.5 to 2 s and from 3 to 4.5 s, and there is
        // a keyframe every second.
        for (to, words) in [(1_900_000, "Salom dunyo"), (4_200_000, "Ikkinchi"), (2_500_000, ""), (4_800_000, "")] {
            d.seek(to).unwrap();
            let mut got = String::new();
            while let Some(p) = d.read_packet().unwrap() {
                if p.stream == v && p.pts > to {
                    break;
                }
                if p.stream == text && p.pts <= to && p.pts + p.duration > to {
                    got += &String::from_utf8_lossy(&p.data);
                }
            }
            assert!(got.contains(words) && got.trim_matches('\0').is_empty() == words.is_empty(), "{name} at {to}: {got:?}");
        }
    }
}
