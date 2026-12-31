//! Files whose writers left out the record a decoder starts from, as happens
//! when a stream is saved as it comes. H.264 and HEVC need parameter sets;
//! streams repeat them in front of the keyframes, so they are taken from there.

use velo_core::{Codec, Extradata, StreamInfo};

use crate::bits::{self, Size};

/// Bytes of the sample entry of a picture before the boxes in it.
pub const PICTURE: usize = 78;
/// Records without parameter sets, for NAL units with a length of 4 bytes.
const NO_AVCC: [u8; 7] = [1, 0, 0, 0, 0xff, 0xe0, 0];
const NO_HVCC: [u8; 23] = [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xf0, 0, 0xfc, 0xfd, 0xf8, 0xf8, 0, 0, 0, 3, 0];

/// The boxes in `b`: names and contents.
pub fn boxes(mut b: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    std::iter::from_fn(move || {
        let len = u32::from_be_bytes(b.get(..4)?.try_into().ok()?) as usize;
        let found = (b.get(4..8)?, b.get(8..len)?);
        b = &b[len..];
        Some(found)
    })
}

/// Follows a list of `count` parameter sets from `at` on and returns its end.
fn past_sets(record: &[u8], mut at: usize, count: usize) -> Option<usize> {
    for _ in 0..count {
        let len = record.get(at..at + 2)?;
        at += 2 + u16::from_be_bytes([len[0], len[1]]) as usize;
    }
    (at <= record.len()).then_some(at)
}

/// Whether an `avcC` record can be read to its end, and has parameter sets.
fn avcc(record: &[u8]) -> Option<bool> {
    if record.len() < 7 || record[0] != 1 {
        return None;
    }
    let count = record[5] & 0x1f;
    let at = past_sets(record, 6, count as usize)?;
    past_sets(record, at + 1, *record.get(at)? as usize)?;
    Some(count > 0)
}

/// The same for an `hvcC` record.
fn hvcc(record: &[u8]) -> Option<bool> {
    if record.len() < 23 {
        return None;
    }
    let mut at = 23;
    for _ in 0..record[22] {
        let count = record.get(at + 1..at + 3)?;
        at = past_sets(record, at + 3, u16::from_be_bytes([count[0], count[1]]) as usize)?;
    }
    Some(record[22] > 0)
}

/// The sample entry of an MP4 track with a record that can be read, if it has
/// to be another one than `entry`.
fn entry(name: &[u8], entry: &[u8]) -> Option<Vec<u8>> {
    let (as_name, record_name, empty) = match name {
        b"avc1" | b"avc3" => (b"avc1", b"avcC", &NO_AVCC[..]),
        b"hvc1" => (b"hvc1", b"hvcC", &NO_HVCC[..]),
        b"hev1" => (b"hev1", b"hvcC", &NO_HVCC[..]),
        _ => return None,
    };
    let (fixed, rest) = entry.split_at_checked(PICTURE)?;
    let good = |r: &[u8]| if record_name == b"avcC" { avcc(r) } else { hvcc(r) }.is_some();
    let record = boxes(rest).find(|b| b.0 == record_name && good(b.1)).map(|b| b.1);
    // The parser looks for the HEVC record in the first place only.
    let in_place = record_name == b"avcC" || boxes(rest).next().is_some_and(|b| b.0 == record_name);
    // It takes the first record, so there must not be a bad one before it.
    let first = boxes(rest).find(|b| b.0 == record_name).map(|b| b.1);
    if record.is_some() && record == first && in_place && name == as_name {
        return None;
    }
    let mut inside = fixed.to_vec();
    put(&mut inside, record_name, record.unwrap_or(empty));
    for (name, body) in boxes(rest).filter(|b| b.0 != record_name) {
        put(&mut inside, name, body);
    }
    let mut out = Vec::new();
    put(&mut out, as_name, &inside);
    Some(out)
}

fn put(out: &mut Vec<u8>, name: &[u8], body: &[u8]) {
    out.extend((body.len() as u32 + 8).to_be_bytes());
    out.extend(name);
    out.extend(body);
}

/// The first sample entry of a track, the contents of a `trak` box.
fn first_entry(trak: &[u8]) -> Option<(&[u8], &[u8])> {
    let inner = |b, name: &[u8; 4]| boxes(b).find(|b| b.0 == name).map(|b| b.1);
    let stsd = [b"mdia", b"minf", b"stbl", b"stsd"].into_iter().try_fold(trak, inner)?;
    boxes(stsd.get(8..)?).next()
}

/// Whether the parser would stumble over the records in an index, or miss them.
pub fn is_needed(moov: &[u8]) -> bool {
    boxes(moov)
        .filter(|b| b.0 == b"trak")
        .filter_map(|b| first_entry(b.1))
        .any(|(name, body)| entry(name, body).is_some())
}

/// The index with records that can be read and without what is not used:
/// titles and covers, which may be damaged as well.
pub fn index(moov: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(moov.len() + 64);
    for (name, body) in boxes(moov) {
        match name {
            b"trak" | b"mdia" | b"minf" | b"stbl" => put(&mut out, name, &index(body)),
            b"stsd" if body.len() >= 8 => {
                let mut entries = body[..8].to_vec();
                for (name, body) in boxes(&body[8..]) {
                    match entry(name, body) {
                        Some(e) => entries.extend(e),
                        None => put(&mut entries, name, body),
                    }
                }
                // One longer than the box cannot be taken out of it.
                put(&mut out, name, if entries.len() > 8 { &entries } else { body });
            }
            b"udta" | b"meta" => {}
            _ => put(&mut out, name, body),
        }
    }
    out
}

/// The index without the tracks that `keep` refuses.
pub fn without_tracks(moov: &[u8], mut keep: impl FnMut(&[u8]) -> bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(moov.len());
    for (name, body) in boxes(moov).filter(|b| b.0 != b"trak" || keep(b.1)) {
        put(&mut out, name, body);
    }
    out
}

/// Whether a decoder would have to do without parameter sets.
pub fn lacks_sets(s: &StreamInfo) -> bool {
    match (&s.extradata, s.codec) {
        (Extradata::Avcc(r), _) => avcc(r) != Some(true),
        (Extradata::Hvcc(r), _) => hvcc(r) != Some(true),
        (Extradata::None, Codec::H264 | Codec::Hevc) => true,
        _ => false,
    }
}

/// Completes the colours the container gives with those in the stream, which
/// count if the two disagree: they were there first. Also whether there may be
/// interlaced pictures.
pub fn colours(s: &mut StreamInfo) {
    // The first sequence parameter set in the record.
    let found = match &s.extradata {
        Extradata::Avcc(r) if avcc(r) == Some(true) => r.get(8..).and_then(bits::h264_size),
        Extradata::Hvcc(r) if hvcc(r) == Some(true) => hevc_sps(r).and_then(bits::hevc_size),
        _ => None,
    };
    if let Some(size) = found {
        s.codes = size.codes.or(s.codes);
        s.interlacing = size.interlacing;
    }
}

fn hevc_sps(record: &[u8]) -> Option<&[u8]> {
    let mut at = 23;
    for _ in 0..record[22] {
        let kind = record.get(at)? & 0x3f;
        let count = u16::from_be_bytes([*record.get(at + 1)?, *record.get(at + 2)?]) as usize;
        if kind == 33 && count > 0 {
            return record.get(at + 5..past_sets(record, at + 3, 1)?);
        }
        at = past_sets(record, at + 3, count)?;
    }
    None
}

/// The parameter sets in a record.
pub fn sets(record: &[u8], hevc: bool) -> Vec<&[u8]> {
    let mut found = Vec::new();
    let mut list = |mut at: usize, count: usize| {
        for _ in 0..count {
            let end = past_sets(record, at, 1)?;
            found.push(&record[at + 2..end]);
            at = end;
        }
        Some(at)
    };
    let read = |list: &mut dyn FnMut(usize, usize) -> Option<usize>| {
        if hevc {
            let mut at = 23;
            for _ in 0..*record.get(22)? {
                let count = record.get(at + 1..at + 3)?;
                at = list(at + 3, u16::from_be_bytes([count[0], count[1]]) as usize)?;
            }
        } else {
            let at = list(6, (record.get(5)? & 0x1f) as usize)?;
            list(at + 1, *record.get(at)? as usize)?;
        }
        Some(())
    };
    let _ = read(&mut list);
    found
}

/// The NAL units of a packet that has their lengths, in `size` bytes each.
fn with_lengths(mut b: &[u8], size: usize) -> Option<Vec<&[u8]>> {
    let mut units = Vec::new();
    while !b.is_empty() {
        let len = b.get(..size)?.iter().fold(0usize, |a, &b| a << 8 | b as usize);
        units.push(b.get(size..size.checked_add(len)?)?);
        b = &b[size + len..];
    }
    Some(units)
}

/// Completes what is known of a stream from one of its keyframes. Returns
/// whether that had the parameter sets.
pub fn from_keyframe(s: &mut StreamInfo, data: &[u8]) -> bool {
    let hevc = s.codec == Codec::Hevc;
    // A readable record says how long the lengths are.
    let size = match &s.extradata {
        Extradata::Avcc(r) if avcc(r).is_some() => (r[4] & 3) as usize + 1,
        Extradata::Hvcc(r) if hvcc(r).is_some() => (r[21] & 3) as usize + 1,
        _ => 4,
    };
    let lengths = with_lengths(data, size);
    let units = lengths.clone().unwrap_or_else(|| bits::nal_units(data).collect());
    let mut sets: [Vec<&[u8]>; 3] = Default::default();
    for &nal in &units {
        let Some(&head) = nal.first() else { continue };
        let group = match (hevc, head & 0x1f, head >> 1 & 0x3f) {
            (false, 7, _) if nal.len() >= 4 => 0,
            (false, 8, _) => 1,
            (true, _, kind @ 32..=34) => kind as usize - 32,
            _ => continue,
        };
        // The numbers of both fit five bits; no stream has that many.
        if nal.len() <= u16::MAX as usize && sets[group].len() < 16 && !sets[group].contains(&nal) {
            sets[group].push(nal);
        }
    }
    let sps = if hevc { &sets[1] } else { &sets[0] };
    let Some(first) = sps.first() else { return false };
    let picture = if hevc { bits::hevc_size(first) } else { bits::h264_size(first) };
    if let Some(Size { width, height, codes, interlacing, .. }) = picture {
        // What the picture is shown at stays the same.
        let shown = (s.width as f64 * s.pixel_aspect as f64, s.height as f64);
        s.pixel_aspect = velo_core::pixel_aspect((width, height), shown);
        (s.width, s.height) = (width, height);
        s.codes = codes.or(s.codes);
        s.interlacing = interlacing;
    }
    s.extradata = if lengths.is_none() {
        // Start codes: decoders find the sets on their own.
        Extradata::None
    } else {
        let list = |out: &mut Vec<u8>, sets: &[&[u8]]| {
            for set in sets {
                out.extend((set.len() as u16).to_be_bytes());
                out.extend(*set);
            }
        };
        let length = size as u8 - 1;
        if hevc {
            let mut r = NO_HVCC.to_vec();
            r[21] = length;
            for (kind, sets) in (32u8..).zip(&sets).filter(|(_, sets)| !sets.is_empty()) {
                r[22] += 1;
                r.extend([0x80 | kind, 0, sets.len() as u8]);
                list(&mut r, sets);
            }
            Extradata::Hvcc(r)
        } else {
            let mut r = vec![1, first[1], first[2], first[3], 0xfc | length, 0xe0 | sets[0].len() as u8];
            list(&mut r, &sets[0]);
            r.push(sets[1].len() as u8);
            list(&mut r, &sets[1]);
            Extradata::Avcc(r)
        }
    };
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_are_followed_to_their_end() {
        let good = [1, 100, 0, 31, 0xff, 0xe1, 0, 2, 0x67, 0xaa, 1, 0, 2, 0x68, 0xbb];
        assert_eq!(avcc(&good), Some(true));
        for n in 0..good.len() {
            assert_eq!(avcc(&good[..n]), None, "{n} bytes");
        }
        assert_eq!(avcc(&NO_AVCC), Some(false));
        assert_eq!(hvcc(&NO_HVCC), Some(false));
        assert_eq!(hvcc(&NO_HVCC[..22]), None);
    }

    #[test]
    fn sets_are_taken_out_of_records() {
        let good = [1, 100, 0, 31, 0xff, 0xe1, 0, 2, 0x67, 0xaa, 1, 0, 2, 0x68, 0xbb];
        assert_eq!(sets(&good, false), [[0x67, 0xaa], [0x68, 0xbb]]);
        let mut hevc = NO_HVCC.to_vec();
        hevc[22] = 2;
        hevc.extend([0xa0, 0, 1, 0, 2, 0x40, 1, 0xa1, 0, 2, 0, 1, 0x42, 0, 1, 0x43]);
        assert_eq!(sets(&hevc, true), [&[0x40, 1][..], &[0x42], &[0x43]]);
        for n in 0..hevc.len() {
            assert!(sets(&hevc[..n], true).len() < 3 && sets(&good[..n.min(14)], false).len() < 2);
        }
    }

    #[test]
    fn a_good_entry_stays_as_it_is() {
        let mut e = vec![0; PICTURE];
        put(&mut e, b"colr", b"nclx");
        put(&mut e, b"avcC", &NO_AVCC);
        assert_eq!(entry(b"avc1", &e), None);
        assert!(entry(b"avc3", &e).is_some());
        assert_eq!(entry(b"mp4a", &e), None);
        assert_eq!(entry(b"avc1", &e[..40]), None);
    }

    /// The parser wants the HEVC record before all else.
    #[test]
    fn hevc_record_comes_first() {
        let mut e = vec![0; PICTURE];
        put(&mut e, b"colr", b"nclx");
        put(&mut e, b"hvcC", &NO_HVCC);
        let new = entry(b"hvc1", &e).unwrap();
        let names: Vec<&[u8]> = boxes(&new[8 + PICTURE..]).map(|b| b.0).collect();
        assert_eq!(names, [b"hvcC", b"colr"]);
        assert_eq!(entry(b"hvc1", &new[8..]), None);
    }

    fn stream(codec: Codec, extradata: Extradata) -> StreamInfo {
        StreamInfo {
            index: 0,
            kind: velo_core::StreamKind::Video,
            codec,
            extradata,
            width: 1920,
            height: 1080,
            sample_rate: 0,
            channels: 0,
            language: None,
            title: None,
            default: true,
            rotation: 0,
            pixel_aspect: 1.0,
            codes: Default::default(),
            interlacing: None,
        }
    }

    #[test]
    fn sets_come_from_the_keyframe() {
        let lengths = [0, 0, 0, 2, 9, 16, 0, 0, 0, 4, 0x67, 1, 2, 3, 0, 0, 0, 2, 0x68, 7, 0, 0, 0, 1, 0x65];
        let mut s = stream(Codec::H264, Extradata::Avcc(vec![]));
        assert!(lacks_sets(&s));
        assert!(from_keyframe(&mut s, &lengths));
        assert_eq!(s.extradata, Extradata::Avcc(vec![1, 1, 2, 3, 0xff, 0xe1, 0, 4, 0x67, 1, 2, 3, 1, 0, 2, 0x68, 7]));
        assert!(!lacks_sets(&s));

        let codes = [0, 0, 0, 1, 0x67, 1, 2, 3, 0, 0, 1, 0x68, 7, 0, 0, 1, 0x65, 1];
        let mut s = stream(Codec::H264, Extradata::Avcc(vec![]));
        assert!(from_keyframe(&mut s, &codes));
        assert_eq!(s.extradata, Extradata::None);

        let mut s = stream(Codec::H264, Extradata::Avcc(vec![]));
        assert!(!from_keyframe(&mut s, &[0, 0, 0, 1, 0x65]));
    }

    /// Whatever the bytes, no panic.
    #[test]
    fn nonsense_is_harmless() {
        let mut x = 0x2545_f491_4f6c_dd1du64;
        for n in 0..20_000 {
            let mut b: Vec<u8> = (0..n % 140)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    // Small numbers, so that lengths often fit.
                    if x & 0x300 == 0 { x as u8 } else { (x & 7) as u8 }
                })
                .collect();
            for name in [b"avc1", b"avc3", b"hvc1", b"hev1"] {
                entry(name, &b);
            }
            index(&b);
            is_needed(&b);
            if let Some(f) = b.first_mut() {
                *f = 1;
            }
            for (codec, record) in
                [(Codec::H264, Extradata::Avcc(b.clone())), (Codec::Hevc, Extradata::Hvcc(b.clone()))]
            {
                let mut s = stream(codec, record);
                lacks_sets(&s);
                from_keyframe(&mut s, &b);
            }
        }
    }
}
