//! Reads bits, the highest of a byte first.

pub struct Bits<'a> {
    data: &'a [u8],
    /// The next byte to take into `cache`.
    at: usize,
    /// Bits taken but not used yet, at the high end; zeros after them.
    cache: u64,
    have: u32,
}

impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        let mut b = Self { data, at: 0, cache: 0, have: 0 };
        b.fill();
        b
    }

    /// Makes at least 32 bits available. After the end there are zeros, which
    /// no part of a picture begins with.
    #[inline(always)]
    pub fn fill(&mut self) {
        if self.have <= 32 {
            let next = match self.data.get(self.at..self.at + 4) {
                Some(b) => u32::from_be_bytes([b[0], b[1], b[2], b[3]]),
                None => self.last(),
            };
            self.cache |= (next as u64) << (32 - self.have);
            self.have += 32;
            self.at += 4;
        }
    }

    #[cold]
    fn last(&self) -> u32 {
        let rest = self.data.get(self.at..).unwrap_or(&[]);
        (0..4).fold(0, |v, i| v << 8 | *rest.get(i).unwrap_or(&0) as u32)
    }

    /// The next `n` bits, 1 to 32 of them.
    #[inline(always)]
    pub fn peek(&self, n: u32) -> u32 {
        (self.cache >> (64 - n)) as u32
    }

    #[inline(always)]
    pub fn skip(&mut self, n: u32) {
        self.cache <<= n;
        self.have = self.have.wrapping_sub(n);
    }

    /// Takes `n` bits, of those that [`Bits::fill`] made available.
    #[inline(always)]
    pub fn take(&mut self, n: u32) -> u32 {
        let v = self.peek(n);
        self.skip(n);
        v
    }

    /// Takes 1 to 32 bits.
    #[inline(always)]
    pub fn get(&mut self, n: u32) -> u32 {
        self.fill();
        self.take(n)
    }

    #[inline(always)]
    pub fn flag(&mut self) -> bool {
        self.get(1) == 1
    }
}

/// The parts of `data` that start with 00 00 01: the byte after that, and what
/// follows up to the next.
pub fn parts(data: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    let mut at = start_code(data, 0);
    std::iter::from_fn(move || {
        let here = at?;
        let kind = *data.get(here + 3)?;
        at = start_code(data, here + 4);
        Some((kind, &data[here + 4..at.unwrap_or(data.len())]))
    })
}

fn start_code(b: &[u8], mut at: usize) -> Option<usize> {
    loop {
        match b.get(at..at + 3)? {
            [0, 0, 1] => return Some(at),
            // Neither here nor at the next two places.
            [_, _, last] if *last > 1 => at += 3,
            _ => at += 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_come_in_order_and_end_in_zeros() {
        let data: Vec<u8> = (1..=9).collect();
        let mut b = Bits::new(&data);
        assert_eq!((b.get(4), b.get(4), b.get(16), b.get(32)), (0, 1, 0x0203, 0x0405_0607));
        assert_eq!((b.get(7), b.flag(), b.get(12), b.get(32), b.get(32), b.get(1)), (4, false, 0x090, 0, 0, 0));
        assert_eq!(Bits::new(&[]).get(8), 0);
    }

    #[test]
    fn parts_begin_with_start_codes() {
        let data = [9, 9, 0, 0, 1, 0xb3, 5, 0, 0, 0, 1, 0, 0, 0, 1, 7, 1, 2, 0, 0, 1];
        let all: Vec<_> = parts(&data).collect();
        assert_eq!(all, [(0xb3, &[5u8, 0][..]), (0, &[]), (7, &[1, 2])]);
        assert_eq!(parts(&[0, 0]).count(), 0);
    }
}
