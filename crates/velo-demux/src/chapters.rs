//! Chapters of MP4 files. There are two ways to write them, and files often
//! have both: a short list, and a track of text that QuickTime introduced.

use velo_core::{Chapter, Micros};

use crate::mend::boxes;

/// No film has more; a damaged file may say so.
pub const MOST: usize = 2000;

fn inner<'a>(b: &'a [u8], name: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(b).find(|b| b.0 == name).map(|b| b.1)
}

/// The list in `moov`: times in units of 100 ns, and names.
pub fn listed(moov: &[u8]) -> Vec<Chapter> {
    let read = || {
        let b = inner(inner(moov, b"udta")?, b"chpl")?;
        // The second version has four more bytes before the count.
        let mut rest = b.get(if *b.first()? == 0 { 5 } else { 9 }..)?;
        let mut found = Vec::new();
        while let Some((head, more)) = rest.split_at_checked(9) {
            let Some((name, more)) = more.split_at_checked(head[8] as usize) else { break };
            let start = u64::from_be_bytes(head[..8].try_into().ok()?) / 10;
            found.push(Chapter { start: start as Micros, title: String::from_utf8_lossy(name).trim().into() });
            rest = more;
        }
        Some(found)
    };
    read().unwrap_or_default()
}

/// The tracks other tracks name as their chapters: text, and sometimes
/// pictures. They are not there to be played.
pub fn tracks(moov: &[u8]) -> Vec<u32> {
    let traks = boxes(moov).filter(|b| b.0 == b"trak").map(|b| b.1);
    let named = traks.filter_map(|t| inner(inner(t, b"tref")?, b"chap"));
    named.flat_map(|ids| ids.as_chunks::<4>().0.iter().map(|id| u32::from_be_bytes(*id))).collect()
}

/// The text of a sample of such a track: its length, then UTF-8 or UTF-16.
pub fn title(sample: &[u8]) -> String {
    let Some((len, rest)) = sample.split_first_chunk::<2>() else { return String::new() };
    let text = &rest[..rest.len().min(u16::from_be_bytes(*len) as usize)];
    let wide = |unit: fn([u8; 2]) -> u16| {
        String::from_utf16_lossy(&text[2..].as_chunks::<2>().0.iter().map(|b| unit(*b)).collect::<Vec<_>>())
    };
    let text = match text {
        [0xfe, 0xff, ..] => wide(u16::from_be_bytes),
        [0xff, 0xfe, ..] => wide(u16::from_le_bytes),
        _ => String::from_utf8_lossy(text).into(),
    };
    text.trim().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_in_both_encodings() {
        assert_eq!(title(b"\0\x05Kirishencd"), "Kiris");
        assert_eq!(title(&[0, 6, 0xfe, 0xff, 4, 0x1a, 4, 0x38, 9]), "Ки");
        assert_eq!((title(b""), title(b"\0"), title(b"\0\x09ab")), ("".into(), "".into(), "ab".into()));
    }

    #[test]
    fn a_list_that_is_cut_off_is_read_as_far_as_it_goes() {
        let wrap = |name: &[u8], body: &[u8]| [&(body.len() as u32 + 8).to_be_bytes()[..], name, body].concat();
        let entry = |start: u64, name: &str| [&start.to_be_bytes()[..], &[name.len() as u8], name.as_bytes()].concat();
        let list = [vec![1, 0, 0, 0, 0, 0, 0, 0, 3], entry(0, "Bir"), entry(20_000_000, "Ikki")].concat();
        let read = |b: &[u8]| listed(&wrap(b"udta", &wrap(b"chpl", b))).into_iter().map(|c| (c.start, c.title)).collect::<Vec<_>>();
        assert_eq!(read(&list), [(0, "Bir".into()), (2_000_000, "Ikki".into())]);
        assert_eq!(read(&list[..list.len() - 1]), [(0, "Bir".into())]);
        assert_eq!((read(&[]), read(&[1, 0])), (vec![], vec![]));
    }
}
