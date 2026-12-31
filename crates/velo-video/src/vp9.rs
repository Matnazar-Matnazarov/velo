//! The little of a VP9 picture that has to be known before it is decoded: its
//! header, as far as the colours and what later pictures need of it.

use velo_core::Codes;

/// Reads bits, most significant first; `None` past the end.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn bits(&mut self, n: usize) -> Option<u32> {
        (0..n).try_fold(0, |v, _| {
            let b = *self.data.get(self.at / 8)? >> (7 - self.at % 8) & 1;
            self.at += 1;
            Some(v << 1 | b as u32)
        })
    }

    fn bit(&mut self) -> Option<bool> {
        Some(self.bits(1)? == 1)
    }
}

struct Header<'a> {
    rest: Bits<'a>,
    profile: u32,
    key: bool,
    shown: bool,
    /// Whether decoding could start over here in spite of an error before it.
    resilient: bool,
}

/// `None` also for a picture that only repeats an earlier one.
fn header(data: &[u8]) -> Option<Header<'_>> {
    let mut b = Bits { data, at: 0 };
    if b.bits(2)? != 2 {
        return None;
    }
    let profile = b.bits(1)? | b.bits(1)? << 1;
    if profile == 3 {
        b.bits(1)?;
    }
    if b.bit()? {
        return None;
    }
    let (key, shown, resilient) = (!b.bit()?, b.bit()?, b.bit()?);
    Some(Header { rest: b, profile, key, shown, resilient })
}

/// The colours a keyframe says it has.
pub fn colours(data: &[u8]) -> Option<Codes> {
    let Header { mut rest, profile, key: true, .. } = header(data)? else { return None };
    if rest.bits(24)? != 0x49_8342 {
        return None;
    }
    if profile >= 2 {
        rest.bits(1)?;
    }
    let matrix = match rest.bits(3)? {
        1 | 3 | 4 => 6,
        2 => 1,
        5 => 9,
        // Red, green and blue as they are; always the full range.
        7 => return Some(Codes { matrix: 0, full_range: Some(true), ..Codes::default() }),
        _ => 2,
    };
    Some(Codes { matrix, full_range: Some(rest.bit()?), ..Codes::default() })
}

/// Whether nothing later refers to the picture in this packet.
pub fn disposable(data: &[u8]) -> bool {
    // Several pictures in one packet: one of them is there for later ones.
    if data.last().is_some_and(|b| b & 0xe0 == 0xc0) {
        return false;
    }
    let refreshed = || {
        let Header { mut rest, key: false, shown: true, resilient, .. } = header(data)? else { return None };
        if !resilient {
            rest.bits(2)?;
        }
        rest.bits(8)
    };
    refreshed() == Some(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(bits: &str) -> Vec<u8> {
        let bits: Vec<u8> = bits.bytes().filter(|b| *b != b' ').map(|b| b - b'0').collect();
        bits.chunks(8).map(|c| c.iter().enumerate().fold(0, |v, (i, b)| v | b << (7 - i))).collect()
    }

    #[test]
    fn colours_of_a_keyframe() {
        let sync = "01001001 10000011 01000010";
        // Marker, profile 0, not repeated, key, shown, not resilient.
        let read = |rest: &str| colours(&bytes(&format!("10 00 0 0 1 0 {sync} {rest}")));
        assert_eq!(read("010 0 0000"), Some(Codes { matrix: 1, full_range: Some(false), ..Codes::default() }));
        assert_eq!(read("001 1 0000"), Some(Codes { matrix: 6, full_range: Some(true), ..Codes::default() }));
        // Profile 2 has the depth first.
        let ten = colours(&bytes(&format!("10 01 0 0 1 0 {sync} 0 101 0 000")));
        assert_eq!(ten, Some(Codes { matrix: 9, full_range: Some(false), ..Codes::default() }));
        // Not a keyframe, cut off, nothing.
        assert_eq!(colours(&bytes("10 00 0 1 1 0")), None);
        assert_eq!(colours(&bytes("10 00 0 0 1 0 0100")), None);
        assert_eq!(colours(&[]), None);
    }

    #[test]
    fn pictures_nothing_refers_to() {
        // Shown, not resilient, two bits of context, eight of what it replaces.
        assert!(disposable(&bytes("10 00 0 1 1 0 00 00000000 000000")));
        assert!(!disposable(&bytes("10 00 0 1 1 0 00 00000001 000000")));
        assert!(!disposable(&bytes("10 00 0 0 1 0 00 00000000 000000")), "a keyframe");
        assert!(!disposable(&bytes("10 00 0 1 0 0 00 00000000 000000")), "a hidden one");
        // An index of several pictures at the end.
        let mut several = bytes("10 00 0 1 1 0 00 00000000 000000");
        several.push(0xc1);
        assert!(!disposable(&several));
        assert!(!disposable(&[]));
    }
}
