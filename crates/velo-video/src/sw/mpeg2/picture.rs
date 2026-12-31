//! What the headers of a stream and its pictures say.

use velo_core::Codes;

use super::bits::Bits;
use super::tables::{INTRA_WEIGHTS, OTHER_WEIGHTS, SCAN, UNEVEN};

/// What holds for all pictures from here on.
#[derive(Clone, Debug, PartialEq)]
pub struct Sequence {
    pub width: usize,
    pub height: usize,
    /// Of intra blocks and of others, by place.
    pub weights: [[u8; 64]; 2],
    /// MPEG-1 lacks everything that comes in extensions.
    pub mpeg1: bool,
    pub progressive: bool,
    /// Pictures are shown as they come.
    pub low_delay: bool,
    /// Colours are written for every second sample both ways: 1. Others, for
    /// studios, are not read.
    pub chroma: u8,
    pub codes: Codes,
}

impl Sequence {
    pub fn read(b: &[u8]) -> Option<Self> {
        if b.len() < 8 {
            return None;
        }
        let mut b = Bits::new(b);
        let (width, height) = (b.get(12) as usize, b.get(12) as usize);
        // Shape, rate, bits per second, a marker, buffer size and a flag.
        b.get(4 + 4 + 18);
        b.get(1 + 10 + 1);
        let mut weights = [INTRA_WEIGHTS, OTHER_WEIGHTS];
        for w in &mut weights {
            if b.flag() {
                read_weights(&mut b, w);
            }
        }
        (width > 0 && height > 0).then_some(Self {
            width,
            height,
            weights,
            mpeg1: true,
            progressive: true,
            low_delay: false,
            chroma: 1,
            codes: Codes::default(),
        })
    }

    pub fn extend(&mut self, b: &[u8]) {
        let mut b = Bits::new(b);
        match b.get(4) {
            1 => {
                b.get(8);
                self.mpeg1 = false;
                self.progressive = b.flag();
                self.chroma = b.get(2) as u8;
                self.width = self.width & 0xfff | (b.get(2) as usize) << 12;
                self.height = self.height & 0xfff | (b.get(2) as usize) << 12;
                b.get(12 + 1 + 8);
                self.low_delay = b.flag();
            }
            2 => {
                b.get(3);
                if b.flag() {
                    let mut code = || b.get(8) as u8;
                    let (primaries, transfer, matrix) = (code(), code(), code());
                    // Zero is not allowed here, and means RGB elsewhere.
                    if matrix != 0 {
                        self.codes = Codes { primaries, transfer, matrix, full_range: None };
                    }
                }
            }
            3 => {
                for w in &mut self.weights {
                    if b.flag() {
                        read_weights(&mut b, w);
                    }
                }
            }
            _ => {}
        }
    }
}

fn read_weights(b: &mut Bits, weights: &mut [u8; 64]) {
    for at in SCAN[0] {
        weights[at as usize] = (b.get(8) as u8).max(1);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    I,
    P,
    B,
}

impl Kind {
    /// Other pictures are predicted from it.
    pub fn is_reference(self) -> bool {
        self != Self::B
    }
}

/// The kind of picture a header (what follows 00 00 01 00) announces.
pub fn kind(header: &[u8]) -> Option<Kind> {
    match header.get(1)? >> 3 & 7 {
        1 => Some(Kind::I),
        2 => Some(Kind::P),
        3 => Some(Kind::B),
        // MPEG-1 pictures of means only, for looking through quickly.
        _ => None,
    }
}

/// What holds for one picture, which may be only the upper or the lower field
/// of a frame: every other line of it.
#[derive(Clone, Debug)]
pub struct Picture {
    pub kind: Kind,
    pub mpeg1: bool,
    /// Vectors count whole samples (MPEG-1), forward and backward.
    pub whole: [bool; 2],
    /// Range of vectors: forward and backward, across and down.
    pub range: [[u8; 2]; 2],
    /// How many bits less than eleven the means have.
    pub dc_shift: u32,
    /// `None` for a frame, else whether it is the lower field.
    pub field: Option<bool>,
    /// The upper field was taken first.
    pub top_first: bool,
    /// Every macroblock moves as a whole and is transformed as a whole.
    pub plain: bool,
    /// Intra macroblocks have vectors too, for when others are lost.
    pub spare_vectors: bool,
    pub uneven_steps: bool,
    pub second_table: bool,
    /// Coefficients come in the order that suits fields.
    pub alternate: bool,
    /// Both fields were taken at the same time.
    pub progressive: bool,
    /// For intra blocks and others: where each coefficient goes (in a block
    /// written column by column), and its weight.
    pub order: [[(u8, u8); 64]; 2],
}

impl Picture {
    pub fn read(b: &[u8], s: &Sequence) -> Option<Self> {
        let kind = kind(b)?;
        let mut b = Bits::new(b);
        b.get(10 + 3);
        b.get(16);
        let (mut whole, mut range) = ([false; 2], [[1; 2]; 2]);
        for i in 0..kind as usize {
            whole[i] = b.flag();
            range[i] = [b.get(3).max(1) as u8; 2];
        }
        let mut p = Self {
            kind,
            mpeg1: s.mpeg1,
            whole,
            range,
            dc_shift: 3,
            field: None,
            top_first: true,
            plain: true,
            spare_vectors: false,
            uneven_steps: false,
            second_table: false,
            alternate: false,
            progressive: true,
            order: [[(0, 0); 64]; 2],
        };
        p.set_order(s);
        Some(p)
    }

    pub fn extend(&mut self, b: &[u8], s: &Sequence) {
        let mut b = Bits::new(b);
        match b.get(4) {
            8 => {}
            // The weights have changed.
            3 => return self.set_order(s),
            _ => return,
        }
        self.whole = [false; 2];
        for v in self.range.as_flattened_mut() {
            *v = (b.get(4) as u8).clamp(1, 9);
        }
        self.dc_shift = 3 - b.get(2);
        self.field = match b.get(2) {
            1 => Some(false),
            2 => Some(true),
            _ => None,
        };
        self.top_first = b.flag();
        // Fields have no frame to move or transform as a whole.
        self.plain = b.flag() && self.field.is_none();
        self.spare_vectors = b.flag();
        self.uneven_steps = b.flag();
        self.second_table = b.flag();
        self.alternate = b.flag();
        b.get(2);
        self.progressive = b.flag() && self.field.is_none();
        self.set_order(s);
    }

    fn set_order(&mut self, s: &Sequence) {
        for (order, weights) in self.order.iter_mut().zip(&s.weights) {
            for (o, at) in order.iter_mut().zip(SCAN[self.alternate as usize]) {
                *o = (at % 8 * 8 + at / 8, weights[at as usize]);
            }
        }
    }

    /// The step of the quantiser, in halves.
    pub fn step(&self, code: u32) -> i32 {
        if self.uneven_steps { UNEVEN[code as usize & 31] as i32 } else { code as i32 * 2 }
    }
}
