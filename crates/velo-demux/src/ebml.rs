//! The elements Matroska files are made of: an id, a size and the contents,
//! which often are elements again.

use std::io::{self, ErrorKind};

use crate::Source;

pub const EBML: u32 = 0x1a45_dfa3;
pub const SEGMENT: u32 = 0x1853_8067;
pub const SEEK_HEAD: u32 = 0x114d_9b74;
pub const SEEK: u32 = 0x4dbb;
pub const SEEK_ID: u32 = 0x53ab;
pub const SEEK_POSITION: u32 = 0x53ac;
pub const INFO: u32 = 0x1549_a966;
pub const TIMESTAMP_SCALE: u32 = 0x2a_d7b1;
pub const DURATION: u32 = 0x4489;
pub const TRACKS: u32 = 0x1654_ae6b;
pub const CHAPTERS: u32 = 0x1043_a770;
pub const TAGS: u32 = 0x1254_c367;
pub const ATTACHMENTS: u32 = 0x1941_a469;
pub const ATTACHED_FILE: u32 = 0x61a7;
pub const FILE_NAME: u32 = 0x466e;
pub const FILE_TYPE: u32 = 0x4660;
pub const FILE_DATA: u32 = 0x465c;
pub const CUES: u32 = 0x1c53_bb6b;
pub const CUE_POINT: u32 = 0xbb;
pub const CUE_TIME: u32 = 0xb3;
pub const CUE_TRACK_POSITIONS: u32 = 0xb7;
pub const CUE_TRACK: u32 = 0xf7;
pub const CUE_CLUSTER_POSITION: u32 = 0xf1;
pub const CUE_RELATIVE_POSITION: u32 = 0xf0;
pub const CUE_DURATION: u32 = 0xb2;
pub const CLUSTER: u32 = 0x1f43_b675;
pub const TIMESTAMP: u32 = 0xe7;
pub const POSITION: u32 = 0xa7;
pub const PREV_SIZE: u32 = 0xab;
pub const SILENT_TRACKS: u32 = 0x5854;
pub const SIMPLE_BLOCK: u32 = 0xa3;
pub const BLOCK_GROUP: u32 = 0xa0;
pub const BLOCK: u32 = 0xa1;
pub const BLOCK_DURATION: u32 = 0x9b;
pub const REFERENCE_BLOCK: u32 = 0xfb;
pub const ENCRYPTED_BLOCK: u32 = 0xaf;
pub const VOID: u32 = 0xec;
pub const CRC: u32 = 0xbf;

/// What is in front of the contents of an element.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Head {
    pub id: u32,
    /// Bytes until the contents.
    pub len: usize,
    /// Bytes of the contents. Files written as they are recorded do not say.
    pub size: Option<u64>,
}

/// A number that says itself how long it is, and that length. All ones mean
/// that it is not known.
pub fn number(b: &[u8]) -> Option<(Option<u64>, usize)> {
    let len = b.first()?.leading_zeros() as usize + 1;
    let raw = b.get(..len).filter(|_| len <= 8)?;
    let ones = (1u64 << (7 * len)) - 1;
    let n = unsigned(raw) & ones;
    Some(((n != ones).then_some(n), len))
}

pub fn unsigned(b: &[u8]) -> u64 {
    b.iter().fold(0, |n, &b| n << 8 | b as u64)
}

impl Head {
    /// Most bytes one takes.
    pub const MOST: usize = 12;

    pub fn of(b: &[u8]) -> Option<Self> {
        let len = b.first()?.leading_zeros() as usize + 1;
        let id = unsigned(b.get(..len).filter(|_| len <= 4)?) as u32;
        let (size, n) = number(&b[len..])?;
        Some(Self { id, len: len + n, size })
    }
}

/// The elements in `b`: ids and contents, up to one that is damaged.
pub fn elements(mut b: &[u8]) -> impl Iterator<Item = (u32, &[u8])> {
    std::iter::from_fn(move || {
        let h = Head::of(b)?;
        let end = usize::try_from(h.size?).ok()?.checked_add(h.len)?;
        let found = b.get(h.len..end)?;
        b = &b[end..];
        Some((h.id, found))
    })
}

/// Writes an element.
pub fn element(id: u32, contents: &[u8]) -> Vec<u8> {
    let id = id.to_be_bytes();
    let mut b = id[id.iter().take_while(|b| **b == 0).count()..].to_vec();
    b.extend((1u64 << 56 | contents.len() as u64).to_be_bytes());
    b.extend(contents);
    b
}

/// Reads a file from wherever it is asked to. What comes next is mostly close
/// by, so a little more is read each time.
pub struct Window {
    file: Source,
    size: u64,
    at: u64,
    buf: Vec<u8>,
    /// Why something could not be read.
    pub error: Option<io::Error>,
}

impl Window {
    /// Holds the heads of many small packets, and costs little next to a
    /// large one, which is read past it.
    const LEN: usize = 16 << 10;

    pub fn new(file: Source) -> io::Result<Self> {
        Ok(Self { size: file.size()?, file, at: 0, buf: Vec::new(), error: None })
    }

    pub fn is_endless(&self) -> bool {
        self.file.is_endless()
    }

    /// Bytes in the file. It may still grow, as while it is downloaded.
    pub fn size(&mut self, wanted: u64) -> u64 {
        if wanted > self.size {
            self.size = self.file.size().unwrap_or(self.size);
        }
        self.size
    }

    /// Up to `n` bytes from `at` on: fewer at the end of the file, none where
    /// it cannot be read.
    pub fn peek(&mut self, at: u64, n: usize) -> &[u8] {
        let n = (self.size(at.saturating_add(n as u64)).saturating_sub(at)).min(n as u64) as usize;
        let held = at.checked_sub(self.at).filter(|skip| skip + n as u64 <= self.buf.len() as u64);
        let skip = held.unwrap_or_else(|| {
            let len = (self.size.saturating_sub(at)).min(n.max(Self::LEN) as u64) as usize;
            self.buf.resize(len, 0);
            self.at = at;
            // Fewer than there should be if it is only now known where it ends.
            let got = self.file.read_at(&mut self.buf, at).unwrap_or_else(|e| {
                self.error = Some(e);
                0
            });
            self.buf.truncate(got);
            0
        }) as usize;
        self.buf.get(skip..(skip + n).min(self.buf.len())).unwrap_or_default()
    }

    pub fn head(&mut self, at: u64) -> Option<Head> {
        Head::of(self.peek(at, Head::MOST))
    }

    /// Appends `len` bytes from `at` on to `to`.
    pub fn read(&mut self, at: u64, len: usize, to: &mut Vec<u8>) -> io::Result<()> {
        if at.saturating_add(len as u64) > self.size(at.saturating_add(len as u64)) {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        let held = at.checked_sub(self.at).and_then(|skip| self.buf.get(skip as usize..)).unwrap_or_default();
        let held = &held[..held.len().min(len)];
        to.reserve_exact(len);
        to.extend(held);
        let (from, start) = (at + held.len() as u64, to.len());
        to.resize(start + len - held.len(), 0);
        self.file.read_exact_at(&mut to[start..], from)
    }

    /// The contents of the element at `at`, if it is `id` and not longer than
    /// anything that has to be held at once.
    pub fn element(&mut self, at: u64, id: u32) -> Option<Vec<u8>> {
        const MOST: u64 = 64 << 20;
        let h = self.head(at).filter(|h| h.id == id)?;
        let size = h.size.filter(|s| *s <= MOST)?;
        let mut b = Vec::new();
        self.read(at + h.len as u64, size as usize, &mut b).ok()?;
        Some(b)
    }

    /// Looks for `mark` in the `limit` bytes from `from` on; `fits` says
    /// whether what is found is really that.
    pub fn find(&mut self, mark: [u8; 4], from: u64, limit: u64, fits: impl Fn(&mut Self, u64) -> bool) -> Option<u64> {
        const STEP: usize = 256 << 10;
        let end = self.size(from.saturating_add(limit)).min(from.saturating_add(limit));
        let mut buf = Vec::new();
        let mut at = from;
        while at + 4 <= end {
            let len = (end - at).min(STEP as u64) as usize;
            buf.resize(len, 0);
            // A part that cannot be read has nothing to be found in it.
            if self.file.read_exact_at(&mut buf, at).is_ok() {
                let mut i = 0;
                while let Some(n) = buf[i..].iter().position(|b| *b == mark[0]) {
                    i += n;
                    if buf[i..].starts_with(&mark) && fits(self, at + i as u64) {
                        return Some(at + i as u64);
                    }
                    i += 1;
                }
            }
            // The mark may lie across the end of this part.
            at += (len as u64 - 3).max(1);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heads_and_numbers() {
        assert_eq!(number(&[0x81]), Some((Some(1), 1)));
        assert_eq!(number(&[0x40, 0x02, 9]), Some((Some(2), 2)));
        assert_eq!(number(&[0xff]), Some((None, 1)));
        assert_eq!(number(&[0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]), Some((None, 8)));
        assert_eq!((number(&[0]), number(&[0x40]), number(&[])), (None, None, None));
        assert_eq!(Head::of(&[0x1f, 0x43, 0xb6, 0x75, 0xff]), Some(Head { id: CLUSTER, len: 5, size: None }));
        assert_eq!(Head::of(&[0xa3, 0x85, 1]), Some(Head { id: SIMPLE_BLOCK, len: 2, size: Some(5) }));
        assert_eq!((Head::of(&[0, 0x81]), Head::of(&[0x08; 12]), Head::of(&[0x1f, 0x43])), (None, None, None));
    }

    #[test]
    fn elements_are_read_as_written() {
        let b = [element(TIMESTAMP, &[1, 2]), element(CLUSTER, &element(VOID, &[])), vec![0; 3]].concat();
        let found: Vec<_> = elements(&b).collect();
        assert_eq!(found, [(TIMESTAMP, &[1, 2][..]), (CLUSTER, &element(VOID, &[])[..])]);
    }

    #[test]
    fn a_window_reads_the_same_as_the_file() {
        let path = std::env::temp_dir().join(format!("velo-window-{}", std::process::id()));
        let all: Vec<u8> = (0..700_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
        std::fs::write(&path, &all).unwrap();
        let mut w = Window::new(std::fs::File::open(&path).unwrap().into()).unwrap();
        for (at, n) in [(0, 10), (5, 20), (16_380, 10), (3, 4), (100_000, 50_000), (699_995, 5), (699_995, 50), (800_000, 5)] {
            let want = &all[at.min(all.len())..(at + n).min(all.len())];
            assert_eq!(w.peek(at as u64, n), want, "{at}+{n}");
            let mut read = vec![7];
            assert_eq!(w.read(at as u64, n, &mut read).is_ok(), at + n <= all.len());
            if at + n <= all.len() {
                assert_eq!(&read[1..], want);
            }
        }
        // Also across the parts it is searched in.
        for at in [0, 262_139, 262_142, 262_144, 699_996] {
            let mark = all[at..at + 4].try_into().unwrap();
            assert_eq!(w.find(mark, 0, u64::MAX, |_, p| p == at as u64), Some(at as u64));
        }
        // The file grows.
        std::fs::write(&path, [&all[..], &[1, 2, 3]].concat()).unwrap();
        assert_eq!(w.peek(700_000, 9), [1, 2, 3]);
        std::fs::remove_file(&path).unwrap();
    }
}
