//! The code tables of ISO/IEC 13818-2 (MPEG-2 video), written as they are
//! printed there: bits as text, so that they can be compared.

use std::sync::LazyLock;

/// What a code stands for, and its length in bits. Length 0: no such code.
#[derive(Clone, Copy, Default)]
pub struct Entry<T> {
    pub value: T,
    pub len: u8,
}

/// Looks codes up by the next `BITS` bits.
pub struct Codes<T, const N: usize>([Entry<T>; N]);

impl<T: Copy + Default, const N: usize> Codes<T, N> {
    pub const BITS: u32 = N.ilog2();

    fn new(codes: &[(&str, T)]) -> Self {
        let mut all = [Entry::default(); N];
        for &(code, value) in codes {
            let (bits, len) = parse(code);
            let free = Self::BITS - len as u32;
            for e in &mut all[bits << free..(bits + 1) << free] {
                debug_assert_eq!(e.len, 0, "two codes begin alike: {code}");
                *e = Entry { value, len };
            }
        }
        Self(all)
    }

    /// The code at the start of `bits`, of which the last `BITS` count.
    #[inline(always)]
    pub fn get(&self, bits: u32) -> Entry<T> {
        self.0[bits as usize & (N - 1)]
    }
}

fn parse(code: &str) -> (usize, u8) {
    code.bytes().filter(|b| *b != b' ').fold((0, 0), |(v, n), b| (v << 1 | (b - b'0') as usize, n + 1))
}

/// B.1. How many macroblocks further on the next one is.
pub static ADDRESS: LazyLock<Codes<u8, 2048>> = LazyLock::new(|| {
    Codes::new(&[
        ("1", 1), ("011", 2), ("010", 3), ("0011", 4), ("0010", 5), ("0001 1", 6), ("0001 0", 7), ("0000 111", 8),
        ("0000 110", 9), ("0000 1011", 10), ("0000 1010", 11), ("0000 1001", 12), ("0000 1000", 13),
        ("0000 0111", 14), ("0000 0110", 15), ("0000 0101 11", 16), ("0000 0101 10", 17), ("0000 0101 01", 18),
        ("0000 0101 00", 19), ("0000 0100 11", 20), ("0000 0100 10", 21), ("0000 0100 011", 22),
        ("0000 0100 010", 23), ("0000 0100 001", 24), ("0000 0100 000", 25), ("0000 0011 111", 26),
        ("0000 0011 110", 27), ("0000 0011 101", 28), ("0000 0011 100", 29), ("0000 0011 011", 30),
        ("0000 0011 010", 31), ("0000 0011 001", 32), ("0000 0011 000", 33), ("0000 0001 000", SKIP_33),
        ("0000 0001 111", STUFFING),
    ])
});
pub const SKIP_33: u8 = 100;
/// Only in MPEG-1.
pub const STUFFING: u8 = 101;

/// What a macroblock has.
pub const QUANT: u8 = 1;
pub const FORWARD: u8 = 2;
pub const BACKWARD: u8 = 4;
pub const PATTERN: u8 = 8;
pub const INTRA: u8 = 16;

/// B.2, B.3 and B.4, for I, P and B pictures.
pub static KIND: LazyLock<[Codes<u8, 64>; 3]> = LazyLock::new(|| {
    [
        Codes::new(&[("1", INTRA), ("01", INTRA | QUANT)]),
        Codes::new(&[
            ("1", FORWARD | PATTERN),
            ("01", PATTERN),
            ("001", FORWARD),
            ("0001 1", INTRA),
            ("0001 0", QUANT | FORWARD | PATTERN),
            ("0000 1", QUANT | PATTERN),
            ("0000 01", QUANT | INTRA),
        ]),
        Codes::new(&[
            ("10", FORWARD | BACKWARD),
            ("11", FORWARD | BACKWARD | PATTERN),
            ("010", BACKWARD),
            ("011", BACKWARD | PATTERN),
            ("0010", FORWARD),
            ("0011", FORWARD | PATTERN),
            ("0001 1", INTRA),
            ("0001 0", QUANT | FORWARD | BACKWARD | PATTERN),
            ("0000 11", QUANT | FORWARD | PATTERN),
            ("0000 10", QUANT | BACKWARD | PATTERN),
            ("0000 01", QUANT | INTRA),
        ]),
    ]
});

/// B.9. Which blocks of a macroblock have coefficients, the first in the
/// highest of six bits.
pub static BLOCKS: LazyLock<Codes<u8, 512>> = LazyLock::new(|| {
    Codes::new(&[
        ("111", 60), ("1101", 4), ("1100", 8), ("1011", 16), ("1010", 32), ("1001 1", 12), ("1001 0", 48),
        ("1000 1", 20), ("1000 0", 40), ("0111 1", 28), ("0111 0", 44), ("0110 1", 52), ("0110 0", 56),
        ("0101 1", 1), ("0101 0", 61), ("0100 1", 2), ("0100 0", 62), ("0011 11", 24), ("0011 10", 36),
        ("0011 01", 3), ("0011 00", 63), ("0010 111", 5), ("0010 110", 9), ("0010 101", 17), ("0010 100", 33),
        ("0010 011", 6), ("0010 010", 10), ("0010 001", 18), ("0010 000", 34), ("0001 1111", 7),
        ("0001 1110", 11), ("0001 1101", 19), ("0001 1100", 35), ("0001 1011", 13), ("0001 1010", 49),
        ("0001 1001", 21), ("0001 1000", 41), ("0001 0111", 14), ("0001 0110", 50), ("0001 0101", 22),
        ("0001 0100", 42), ("0001 0011", 15), ("0001 0010", 51), ("0001 0001", 23), ("0001 0000", 43),
        ("0000 1111", 25), ("0000 1110", 37), ("0000 1101", 26), ("0000 1100", 38), ("0000 1011", 29),
        ("0000 1010", 45), ("0000 1001", 53), ("0000 1000", 57), ("0000 0111", 30), ("0000 0110", 46),
        ("0000 0101", 54), ("0000 0100", 58), ("0000 0011 1", 31), ("0000 0011 0", 47), ("0000 0010 1", 55),
        ("0000 0010 0", 59), ("0000 0001 1", 27), ("0000 0001 0", 39), ("0000 0000 1", 0),
    ])
});

/// B.10, without the sign that follows all but the first.
pub static MOTION: LazyLock<Codes<u8, 1024>> = LazyLock::new(|| {
    Codes::new(&[
        ("1", 0), ("01", 1), ("001", 2), ("0001", 3), ("0000 11", 4), ("0000 101", 5), ("0000 100", 6),
        ("0000 011", 7), ("0000 0101 1", 8), ("0000 0101 0", 9), ("0000 0100 1", 10), ("0000 0100 01", 11),
        ("0000 0100 00", 12), ("0000 0011 11", 13), ("0000 0011 10", 14), ("0000 0011 01", 15),
        ("0000 0011 00", 16),
    ])
});

/// B.12 and B.13: how many bits the change of the mean takes, for brightness
/// and for colours.
pub static DC_SIZE: LazyLock<[Codes<u8, 1024>; 2]> = LazyLock::new(|| {
    [
        Codes::new(&[
            ("100", 0), ("00", 1), ("01", 2), ("101", 3), ("110", 4), ("1110", 5), ("1111 0", 6), ("1111 10", 7),
            ("1111 110", 8), ("1111 1110", 9), ("1111 1111 0", 10), ("1111 1111 1", 11),
        ]),
        Codes::new(&[
            ("00", 0), ("01", 1), ("10", 2), ("110", 3), ("1110", 4), ("1111 0", 5), ("1111 10", 6),
            ("1111 110", 7), ("1111 1110", 8), ("1111 1111 0", 9), ("1111 1111 10", 10), ("1111 1111 11", 11),
        ]),
    ]
});

/// A number of zeros and the coefficient after them, without its sign.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Run {
    pub zeros: u8,
    pub level: u8,
}

/// In place of zeros: no more coefficients, or one that has no code.
pub const END: u8 = 64;
pub const ESCAPE: u8 = 65;

/// Codes for coefficients. Those whose first six bits are not all zero are no
/// longer than eight, which keeps what is looked at most in little memory.
pub struct Runs {
    short: Codes<Run, 256>,
    long: Codes<Run, 1024>,
}

impl Runs {
    fn new(tables: &[&[(&str, u8, u8)]]) -> Self {
        let all = tables.iter().flat_map(|t| t.iter());
        let all: Vec<(String, Run)> =
            all.map(|&(c, zeros, level)| (c.replace(' ', ""), Run { zeros, level })).collect();
        let part = |long: bool| {
            let mine = all.iter().filter(|(c, _)| c.starts_with("000000") == long);
            mine.map(|(c, r)| (&c[if long { 6 } else { 0 }..], *r)).collect::<Vec<_>>()
        };
        let mut long = Codes::new(&part(true));
        for e in long.0.iter_mut().filter(|e| e.len > 0) {
            e.len += 6;
        }
        Self { short: Codes::new(&part(false)), long }
    }

    /// The code at the start of these 16 bits.
    #[inline(always)]
    pub fn get(&self, bits: u32) -> Entry<Run> {
        if bits >= 1 << 10 { self.short.get(bits >> 8) } else { self.long.get(bits) }
    }
}

/// B.14, but for the shorter code that a one has as the very first
/// coefficient; and B.15.
pub static RUNS: LazyLock<[Runs; 2]> = LazyLock::new(|| [Runs::new(&[&ZERO, &BOTH]), Runs::new(&[&ONE, &BOTH])]);

const ZERO: [(&str, u8, u8); 42] = [
    ("10", END, 0),
    ("11", 0, 1),
    ("011", 1, 1),
    ("0100", 0, 2),
    ("0101", 2, 1),
    ("0010 1", 0, 3),
    ("0011 1", 3, 1),
    ("0011 0", 4, 1),
    ("0001 10", 1, 2),
    ("0001 11", 5, 1),
    ("0001 01", 6, 1),
    ("0001 00", 7, 1),
    ("0000 110", 0, 4),
    ("0000 100", 2, 2),
    ("0000 111", 8, 1),
    ("0000 101", 9, 1),
    ("0010 0110", 0, 5),
    ("0010 0001", 0, 6),
    ("0010 0101", 1, 3),
    ("0010 0100", 3, 2),
    ("0010 0111", 10, 1),
    ("0010 0011", 11, 1),
    ("0010 0010", 12, 1),
    ("0010 0000", 13, 1),
    ("0000 0010 10", 0, 7),
    ("0000 0011 00", 1, 4),
    ("0000 0010 11", 2, 3),
    ("0000 0011 11", 4, 2),
    ("0000 0010 01", 5, 2),
    ("0000 0011 10", 14, 1),
    ("0000 0011 01", 15, 1),
    ("0000 0010 00", 16, 1),
    ("0000 0001 1101", 0, 8),
    ("0000 0001 1000", 0, 9),
    ("0000 0001 0011", 0, 10),
    ("0000 0001 0000", 0, 11),
    ("0000 0001 1011", 1, 5),
    ("0000 0001 0100", 2, 4),
    ("0000 0000 1101 0", 0, 12),
    ("0000 0000 1100 1", 0, 13),
    ("0000 0000 1100 0", 0, 14),
    ("0000 0000 1011 1", 0, 15),
];

const ONE: [(&str, u8, u8); 42] = [
    ("0110", END, 0),
    ("10", 0, 1),
    ("010", 1, 1),
    ("110", 0, 2),
    ("0010 1", 2, 1),
    ("0111", 0, 3),
    ("0011 1", 3, 1),
    ("0001 10", 4, 1),
    ("0011 0", 1, 2),
    ("0001 11", 5, 1),
    ("0000 110", 6, 1),
    ("0000 100", 7, 1),
    ("1110 0", 0, 4),
    ("0000 111", 2, 2),
    ("0000 101", 8, 1),
    ("1111 000", 9, 1),
    ("1110 1", 0, 5),
    ("0001 01", 0, 6),
    ("1111 001", 1, 3),
    ("0010 0110", 3, 2),
    ("1111 010", 10, 1),
    ("0010 0001", 11, 1),
    ("0010 0101", 12, 1),
    ("0010 0100", 13, 1),
    ("0001 00", 0, 7),
    ("0010 0111", 1, 4),
    ("1111 1100", 2, 3),
    ("1111 1101", 4, 2),
    ("0000 0010 0", 5, 2),
    ("0000 0010 1", 14, 1),
    ("0000 0011 1", 15, 1),
    ("0000 0011 01", 16, 1),
    ("1111 011", 0, 8),
    ("1111 100", 0, 9),
    ("0010 0011", 0, 10),
    ("0010 0010", 0, 11),
    ("0010 0000", 1, 5),
    ("0000 0011 00", 2, 4),
    ("1111 1010", 0, 12),
    ("1111 1011", 0, 13),
    ("1111 1110", 0, 14),
    ("1111 1111", 0, 15),
];

/// What the two have in common.
const BOTH: [(&str, u8, u8); 71] = [
    ("0000 01", ESCAPE, 0),
    ("0000 0001 1100", 3, 3),
    ("0000 0001 0010", 4, 3),
    ("0000 0001 1110", 6, 2),
    ("0000 0001 0101", 7, 2),
    ("0000 0001 0001", 8, 2),
    ("0000 0001 1111", 17, 1),
    ("0000 0001 1010", 18, 1),
    ("0000 0001 1001", 19, 1),
    ("0000 0001 0111", 20, 1),
    ("0000 0001 0110", 21, 1),
    ("0000 0000 1011 0", 1, 6),
    ("0000 0000 1010 1", 1, 7),
    ("0000 0000 1010 0", 2, 5),
    ("0000 0000 1001 1", 3, 4),
    ("0000 0000 1001 0", 5, 3),
    ("0000 0000 1000 1", 9, 2),
    ("0000 0000 1000 0", 10, 2),
    ("0000 0000 1111 1", 22, 1),
    ("0000 0000 1111 0", 23, 1),
    ("0000 0000 1110 1", 24, 1),
    ("0000 0000 1110 0", 25, 1),
    ("0000 0000 1101 1", 26, 1),
    ("0000 0000 0111 11", 0, 16),
    ("0000 0000 0111 10", 0, 17),
    ("0000 0000 0111 01", 0, 18),
    ("0000 0000 0111 00", 0, 19),
    ("0000 0000 0110 11", 0, 20),
    ("0000 0000 0110 10", 0, 21),
    ("0000 0000 0110 01", 0, 22),
    ("0000 0000 0110 00", 0, 23),
    ("0000 0000 0101 11", 0, 24),
    ("0000 0000 0101 10", 0, 25),
    ("0000 0000 0101 01", 0, 26),
    ("0000 0000 0101 00", 0, 27),
    ("0000 0000 0100 11", 0, 28),
    ("0000 0000 0100 10", 0, 29),
    ("0000 0000 0100 01", 0, 30),
    ("0000 0000 0100 00", 0, 31),
    ("0000 0000 0011 000", 0, 32),
    ("0000 0000 0010 111", 0, 33),
    ("0000 0000 0010 110", 0, 34),
    ("0000 0000 0010 101", 0, 35),
    ("0000 0000 0010 100", 0, 36),
    ("0000 0000 0010 011", 0, 37),
    ("0000 0000 0010 010", 0, 38),
    ("0000 0000 0010 001", 0, 39),
    ("0000 0000 0010 000", 0, 40),
    ("0000 0000 0011 111", 1, 8),
    ("0000 0000 0011 110", 1, 9),
    ("0000 0000 0011 101", 1, 10),
    ("0000 0000 0011 100", 1, 11),
    ("0000 0000 0011 011", 1, 12),
    ("0000 0000 0011 010", 1, 13),
    ("0000 0000 0011 001", 1, 14),
    ("0000 0000 0001 0011", 1, 15),
    ("0000 0000 0001 0010", 1, 16),
    ("0000 0000 0001 0001", 1, 17),
    ("0000 0000 0001 0000", 1, 18),
    ("0000 0000 0001 0100", 6, 3),
    ("0000 0000 0001 1010", 11, 2),
    ("0000 0000 0001 1001", 12, 2),
    ("0000 0000 0001 1000", 13, 2),
    ("0000 0000 0001 0111", 14, 2),
    ("0000 0000 0001 0110", 15, 2),
    ("0000 0000 0001 0101", 16, 2),
    ("0000 0000 0001 1111", 27, 1),
    ("0000 0000 0001 1110", 28, 1),
    ("0000 0000 0001 1101", 29, 1),
    ("0000 0000 0001 1100", 30, 1),
    ("0000 0000 0001 1011", 31, 1),
];

/// The order coefficients are written in: from the corner of slow changes to
/// that of fast ones, and one that suits interlaced pictures.
pub const SCAN: [[u8; 64]; 2] = [
    [
        0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21,
        28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61,
        54, 47, 55, 62, 63,
    ],
    [
        0, 8, 16, 24, 1, 9, 2, 10, 17, 25, 32, 40, 48, 56, 57, 49, 41, 33, 26, 18, 3, 11, 4, 12, 19, 27, 34, 42, 50, 58,
        35, 43, 51, 59, 20, 28, 5, 13, 6, 14, 21, 29, 36, 44, 52, 60, 37, 45, 53, 61, 22, 30, 7, 15, 23, 31, 38, 46, 54,
        62, 39, 47, 55, 63,
    ],
];

/// How coarse coefficients are, unless the video says otherwise: finer where
/// the eye is. Those of a difference to another picture are all the same.
pub const INTRA_WEIGHTS: [u8; 64] = [
    8, 16, 19, 22, 26, 27, 29, 34, 16, 16, 22, 24, 27, 29, 34, 37, 19, 22, 26, 27, 29, 34, 34, 38, 22, 22, 26, 27, 29,
    34, 37, 40, 22, 26, 27, 29, 32, 35, 40, 48, 26, 27, 29, 32, 35, 40, 48, 58, 26, 27, 29, 34, 38, 46, 56, 69, 27, 29,
    35, 38, 46, 56, 69, 83,
];
pub const OTHER_WEIGHTS: [u8; 64] = [16; 64];

/// The steps of the quantiser when they are not even.
pub const UNEVEN: [u8; 32] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 12, 14, 16, 18, 20, 22, 24, 28, 32, 36, 40, 44, 48, 52, 56, 64, 72, 80, 88, 96, 104,
    112,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_run_has_one_code() {
        // `Codes::new` finds codes that begin alike; here, that none is missing
        // and none is there twice.
        for table in [&ZERO[..], &ONE[..]] {
            let mut all: Vec<_> = table.iter().chain(&BOTH).map(|c| (c.1, c.2)).collect();
            all.sort_unstable();
            all.dedup();
            assert_eq!(all.len(), 113);
            // Longest level for each number of zeros, B.14 and B.15 alike.
            let longest = |z| all.iter().filter(|c| c.0 == z).map(|c| c.1).max().unwrap();
            assert_eq!([0, 1, 2, 3, 4, 5, 6, 7, 11, 16, 17, 31].map(longest), [40, 18, 5, 4, 3, 3, 3, 2, 2, 2, 1, 1]);
        }
        assert_eq!(RUNS[0].get(0b0000_0000_0001_1011).value, Run { zeros: 31, level: 1 });
        assert_eq!(RUNS[1].get(0b1111_1111_0000_0000).value, Run { zeros: 0, level: 15 });
        assert_eq!(RUNS[0].get(0b0000_0000_0000_1111).len, 0);
    }

    #[test]
    fn a_scan_visits_every_place_once() {
        for scan in SCAN {
            let mut all = scan;
            all.sort_unstable();
            assert!(all.iter().enumerate().all(|(i, &p)| i == p as usize));
        }
    }

    #[test]
    fn the_small_tables_are_whole() {
        // All of these use up the bits they have, but for the start of a start code.
        let used = |lens: Vec<u8>| lens.iter().filter(|&&l| l > 0).count();
        assert_eq!(used((0..1024).map(|i| DC_SIZE[0].get(i).len).collect()), 1024);
        assert_eq!(used((0..1024).map(|i| DC_SIZE[1].get(i).len).collect()), 1024);
        assert_eq!(used((0..512).map(|i| BLOCKS.get(i).len).collect()), 511);
        assert_eq!(used((0..64).map(|i| KIND[1].get(i).len).collect()), 63);
        assert_eq!(used((0..64).map(|i| KIND[2].get(i).len).collect()), 63);
        assert_eq!(used((0..1024).map(|i| MOTION.get(i).len).collect()), 1024 - 12);
        assert_eq!(used((0..2048).map(|i| ADDRESS.get(i).len).collect()), 2048 - 24 + 2);
    }
}
