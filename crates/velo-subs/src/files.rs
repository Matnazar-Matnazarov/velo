//! Files of subtitles that are pictures: `.idx` with `.sub`, as made from DVDs,
//! and `.sup`, as made from Blu-rays. They are as large as an album of music,
//! so only what is about to be needed is read.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::Path;

use velo_core::{Codec, Extradata, Micros, Packet};

use crate::cue::Cue;
use crate::packets::Packets;

/// What is read before and after the moment that is played.
const AROUND: (Micros, Micros) = (20_000_000, 40_000_000);
/// No picture takes up more in a file.
const LARGEST: u64 = 1 << 20;

struct Place {
    time: Micros,
    from: u64,
    long: u64,
}

/// A track in such a file.
pub struct Pictures {
    file: File,
    codec: Codec,
    about: Extradata,
    /// The number of the track, for those from DVDs.
    number: u8,
    places: Vec<Place>,
    packets: Packets,
    /// Which of the places have been read, and are remembered.
    done: Range<usize>,
}

impl Pictures {
    fn new(file: File, codec: Codec, about: Extradata, number: u8, mut places: Vec<Place>) -> Option<Self> {
        // Some lists are not in order.
        places.sort_by_key(|p| p.time);
        let packets = Packets::new(codec, &about);
        (!places.is_empty()).then_some(Self { file, codec, about, number, places, packets, done: 0..0 })
    }

    /// The tracks of an `.idx`, with their languages.
    pub fn of_dvd(list: &str, path: &Path) -> Vec<(Option<String>, Self)> {
        let Some(sub) = ["sub", "SUB", "Sub"].iter().map(|e| path.with_extension(e)).find(|p| p.is_file()) else {
            return Vec::new();
        };
        let end = std::fs::metadata(&sub).map_or(0, |m| m.len());
        let mut tracks: Vec<(Option<String>, u8, Vec<Place>)> = Vec::new();
        let mut delay = 0;
        for (key, value) in list.lines().filter_map(|l| l.split_once(':')) {
            match key.trim() {
                "id" => {
                    let (name, rest) = value.split_once(',').unwrap_or((value, ""));
                    let number =
                        rest.split_once(':').and_then(|(_, n)| n.trim().parse().ok()).unwrap_or(tracks.len() as u8);
                    let name = Some(name.trim()).filter(|n| !n.is_empty() && *n != "--");
                    tracks.push((name.map(str::to_lowercase), number, Vec::new()));
                    delay = 0;
                }
                "delay" => delay += time(value).unwrap_or(0),
                "timestamp" => {
                    let Some((when, at)) = value.split_once(',') else { continue };
                    let at = at.split_once(':').and_then(|(_, at)| u64::from_str_radix(at.trim(), 16).ok());
                    let (Some(when), Some(from)) = (time(when), at.filter(|at| *at < end)) else { continue };
                    if tracks.is_empty() {
                        tracks.push((None, 0, Vec::new()));
                    }
                    let places = &mut tracks.last_mut().expect("just added").2;
                    places.push(Place { time: when + delay, from, long: 0 });
                }
                _ => {}
            }
        }
        // One ends where the next begins, whatever track that is of.
        let mut all: Vec<u64> = tracks.iter().flat_map(|t| t.2.iter().map(|p| p.from)).chain([end]).collect();
        all.sort_unstable();
        let mut out = Vec::new();
        for (name, number, mut places) in tracks {
            for p in &mut places {
                let next = all[all.partition_point(|a| *a <= p.from)];
                p.long = (next - p.from).min(LARGEST);
            }
            let Ok(file) = File::open(&sub) else { continue };
            let about = Extradata::Raw(list.as_bytes().to_vec());
            out.extend(Self::new(file, Codec::VobSub, about, number, places).map(|p| (name, p)));
        }
        out
    }

    /// A `.sup`: segments, each behind the letters `PG` and two times.
    pub fn of_blu_ray(path: &Path) -> Option<Self> {
        let mut places: Vec<Place> = Vec::new();
        let mut r = BufReader::with_capacity(1 << 16, File::open(path).ok()?);
        let mut at = 0;
        let mut head = [0; 13];
        while r.read_exact(&mut head).is_ok() && head.starts_with(b"PG") {
            let long = 13 + u16::from_be_bytes([head[11], head[12]]) as u64;
            // What is on the screen from here on: the start of a page.
            if head[10] == 0x16 {
                let time = u32::from_be_bytes([head[2], head[3], head[4], head[5]]) as Micros * 100 / 9;
                places.push(Place { time, from: at, long: 0 });
            }
            if let Some(p) = places.last_mut() {
                p.long += long;
            }
            at += long;
            r.seek_relative(long as i64 - 13).ok()?;
        }
        places.retain(|p| p.long <= 16 * LARGEST);
        Self::new(File::open(path).ok()?, Codec::Pgs, Extradata::None, 0, places)
    }

    /// What has to be known for `t` and is not yet. `keep` is how far back
    /// cues are remembered.
    pub fn come_to(&mut self, t: Micros, keep: Micros) -> Vec<Cue> {
        let from = self.places.partition_point(|p| p.time < t.saturating_sub(AROUND.0));
        let to = self.places.partition_point(|p| p.time < t.saturating_add(AROUND.1));
        if !(self.done.start..=self.done.end).contains(&from) {
            self.packets = Packets::new(self.codec, &self.about);
            self.done = from..from;
        }
        let mut cues = Vec::new();
        for i in self.done.end..to {
            if let Some(p) = self.packet(i) {
                cues.extend(self.packets.read(&p));
            }
            self.done.end = i + 1;
            let oldest = self.places[i].time - keep;
            let start = self.places.partition_point(|p| p.time <= oldest);
            self.done.start = self.done.start.max(start);
        }
        cues
    }

    fn packet(&mut self, i: usize) -> Option<Packet> {
        let p = &self.places[i];
        let mut raw = Vec::new();
        self.file.seek(SeekFrom::Start(p.from)).ok()?;
        (&self.file).take(p.long).read_to_end(&mut raw).ok()?;
        let data = if self.codec == Codec::Pgs { segments(&raw) } else { subpicture(&raw, 0x20 | self.number)? };
        Some(Packet { stream: 0, pts: p.time, dts: p.time, duration: 0, keyframe: true, data })
    }
}

/// `00:02:12:499`, also with a minus before it.
fn time(s: &str) -> Option<Micros> {
    let s = s.trim();
    let (sign, s) = s.strip_prefix('-').map_or((1, s), |s| (-1, s));
    let mut parts = s.split([':', '.']).map(|p| p.trim().parse::<Micros>().ok().filter(|v| (0..100_000).contains(v)));
    let mut next = || parts.next().flatten();
    let (h, m, s, ms) = (next()?, next()?, next()?, next()?);
    Some(sign * (((h * 60 + m) * 60 + s) * 1000 + ms) * 1000)
}

/// Segments without what is before each in a file.
fn segments(mut b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    while let Some((head, rest)) = b.split_first_chunk::<13>()
        && head.starts_with(b"PG")
    {
        let long = (u16::from_be_bytes([head[11], head[12]]) as usize).min(rest.len());
        out.extend_from_slice(&head[10..]);
        out.extend_from_slice(&rest[..long]);
        b = &rest[long..];
    }
    out
}

/// Puts the picture of a track together from the pieces it comes in, which are
/// those of a program stream.
fn subpicture(b: &[u8], id: u8) -> Option<Vec<u8>> {
    let mut out: Vec<u8> = Vec::new();
    let mut at = 0;
    while let Some(head) = b.get(at..at + 6) {
        let word = u16::from_be_bytes([head[4], head[5]]) as usize;
        if head[..3] != [0, 0, 1] {
            at += 1;
            continue;
        }
        let long = match head[3] {
            0xb9 => 4,
            0xba => 14 + (b.get(at + 13)? & 7) as usize,
            _ => 6 + word,
        };
        if head[3] == 0xbd {
            let piece = &b[at..(at + long).min(b.len())];
            let data = 9 + *piece.get(8)? as usize;
            if piece.get(data) == Some(&id) {
                out.extend_from_slice(&piece[data + 1..]);
            }
            let size = out.first_chunk().map_or(usize::MAX, |&n| u16::from_be_bytes(n) as usize);
            if out.len() >= size {
                return Some(out);
            }
        }
        at += long;
    }
    // Cut off, but its first rows may be there.
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Subtitles, dvd, pgs};

    fn folder(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("velo-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn times() {
        assert_eq!(time(" 01:02:03:045"), Some(3_723_045_000));
        assert_eq!(time("-00:00:01:000"), Some(-1_000_000));
        assert_eq!(time("00:00"), None);
    }

    /// One picture of a track in two pieces, padded like on a disc.
    fn sector(id: u8) -> Vec<u8> {
        let mut out = vec![0, 0, 1, 0xba, 0x44, 0, 4, 0, 4, 1, 1, 0x89, 0xc3, 0xf8];
        let picture = dvd::tests::picture();
        for (i, part) in picture.chunks(picture.len() / 2 + 1).enumerate() {
            let times: &[u8] = if i == 0 { &[0x21, 0, 1, 0, 1] } else { &[] };
            let long = (3 + times.len() + 1 + part.len()) as u16;
            out.extend([0, 0, 1, 0xbd]);
            out.extend(long.to_be_bytes());
            out.extend([0x81, if i == 0 { 0x80 } else { 0 }, times.len() as u8]);
            out.extend_from_slice(times);
            out.push(id);
            out.extend_from_slice(part);
        }
        out.extend([0, 0, 1, 0xbe, 0, 200]);
        out.resize(2048, 0xff);
        out
    }

    #[test]
    fn a_list_with_two_languages() {
        let dir = folder("idx");
        let list = "size: 720x576\nid: en, index: 0\ntimestamp: 00:00:01:000, filepos: 000000000\n\
                    timestamp: 00:10:00:000, filepos: 000001000\nid: ru, index: 1\ndelay: 00:00:01:000\n\
                    timestamp: 00:00:01:000, filepos: 000000800\ntimestamp: 00:00:01:000, filepos: 0ffffffff\n\
                    id: fr, index: 2\n";
        std::fs::write(dir.join("film.idx"), list).unwrap();
        assert!(Subtitles::load(&dir.join("film.idx")).is_empty(), "nothing without the pictures");
        std::fs::write(dir.join("film.sub"), [sector(0x20), sector(0x21), sector(0x20)].concat()).unwrap();
        // Whichever of the two is meant.
        for name in ["film.idx", "film.sub"] {
            let mut subs = Subtitles::load(&dir.join(name));
            let names: Vec<&str> = subs.iter().map(|s| s.name.as_str()).collect();
            assert_eq!(names, ["film.idx (en)", "film.idx (ru)"]);
            let from: Vec<bool> = subs.iter_mut().map(|s| (s.come_to(0), s.any(1_500_000)).1).collect();
            assert_eq!(from, [true, false]);
            assert!(subs[1].any(2_500_000) && !subs[0].any(600_500_000));
            subs[0].come_to(599_000_000);
            assert!(subs[0].any(600_500_000));
            // And back.
            subs[0].come_to(1_000_000);
            assert!(subs[0].any(1_500_000));
        }
        assert_eq!(Subtitles::find_for(&dir.join("film.mkv")), [dir.join("film.idx")]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_from_a_blu_ray() {
        let dir = folder("sup");
        let mut file = Vec::new();
        for i in 0..100u32 {
            let page = pgs::tests::page(i % 2 == 0);
            let mut rest = &page[..];
            while !rest.is_empty() {
                let (one, others) = rest.split_at(3 + u16::from_be_bytes([rest[1], rest[2]]) as usize);
                file.extend_from_slice(b"PG");
                file.extend((i * 10 * 90_000).to_be_bytes());
                file.extend([0; 4]);
                file.extend_from_slice(one);
                rest = others;
            }
        }
        std::fs::write(dir.join("film.sup"), &file).unwrap();
        let mut subs = Subtitles::load(&dir.join("film.sup")).pop().unwrap();
        // On for ten seconds of every twenty, wherever one goes to.
        for s in [5, 15, 25, 500, 515, 505, 40, 985, 995, 0, 119, 101] {
            subs.come_to(s * 1_000_000);
            assert_eq!(subs.any(s * 1_000_000), s / 10 % 2 == 0, "{s}");
            assert!(subs.count() < 30);
        }
        std::fs::write(dir.join("film.sup"), &file[..file.len() - 9]).unwrap();
        assert_eq!(Subtitles::load(&dir.join("film.sup")).len(), 1);
        std::fs::write(dir.join("film.sup"), b"PG").unwrap();
        assert!(Subtitles::load(&dir.join("film.sup")).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn damage_is_survived() {
        let good = sector(0x20);
        for n in 0..300 {
            subpicture(&good[..n], 0x20);
            for value in [0, 1, 0xba, 0xff] {
                let mut bad = good.clone();
                bad[n] = value;
                subpicture(&bad, 0x20);
            }
        }
        assert_eq!(subpicture(&good, 0x20), Some(dvd::tests::picture()));
    }
}
