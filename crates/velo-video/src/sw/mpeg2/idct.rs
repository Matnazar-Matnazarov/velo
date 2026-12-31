//! From coefficients back to samples: the inverse cosine transform, by the
//! method of Arai, Agui and Nakajima, for eight columns side by side.

/// Coefficients. Columns come one after the other, which saves turning the
/// block around once.
pub type Block = [i16; 64];

/// Factors taken out of the transform.
static SCALE: [[f32; 8]; 8] = scale();

/// cos(k * pi / 16) * sqrt(2), and 1 for the first.
const FACTOR: [f64; 8] = [
    1.0,
    1.387_039_845_322_147_5,
    1.306_562_964_876_376_5,
    1.175_875_602_419_359,
    1.0,
    0.785_694_958_387_102_2,
    0.541_196_100_146_197,
    0.275_899_379_282_943,
];

const fn scale() -> [[f32; 8]; 8] {
    let mut s = [[0.0; 8]; 8];
    let mut i = 0;
    while i < 64 {
        s[i / 8][i % 8] = (FACTOR[i / 8] * FACTOR[i % 8] / 8.0) as f32;
        i += 1;
    }
    s
}

type Lanes = [f32; 8];

// Plain loops: the compiler turns these into work on many numbers at once, and
// `array::from_fn` and `map` not.

#[inline(always)]
fn each(a: Lanes, b: Lanes, f: impl Fn(f32, f32) -> f32) -> Lanes {
    let mut out = [0.0; 8];
    for i in 0..8 {
        out[i] = f(a[i], b[i]);
    }
    out
}

#[inline(always)]
fn add(a: Lanes, b: Lanes) -> Lanes {
    each(a, b, |a, b| a + b)
}

#[inline(always)]
fn sub(a: Lanes, b: Lanes) -> Lanes {
    each(a, b, |a, b| a - b)
}

#[inline(always)]
fn mul(a: Lanes, by: f32) -> Lanes {
    each(a, a, |a, _| a * by)
}

/// The transform of eight numbers, for each lane.
#[inline(always)]
fn pass(v: [Lanes; 8]) -> [Lanes; 8] {
    let (sum, difference) = (add(v[0], v[4]), sub(v[0], v[4]));
    let outer = add(v[2], v[6]);
    let inner = sub(mul(sub(v[2], v[6]), std::f32::consts::SQRT_2), outer);
    let even = [add(sum, outer), add(difference, inner), sub(difference, inner), sub(sum, outer)];

    let (z13, z10) = (add(v[5], v[3]), sub(v[5], v[3]));
    let (z11, z12) = (add(v[1], v[7]), sub(v[1], v[7]));
    let z5 = mul(add(z10, z12), 1.847_759_1);
    let o0 = add(z11, z13);
    let o1 = sub(sub(z5, mul(z10, 2.613_126)), o0);
    let o2 = sub(mul(sub(z11, z13), std::f32::consts::SQRT_2), o1);
    let o3 = sub(sub(z5, mul(z12, 1.082_392_2)), o2);
    [
        add(even[0], o0),
        add(even[1], o1),
        add(even[2], o2),
        add(even[3], o3),
        sub(even[3], o3),
        sub(even[2], o2),
        sub(even[1], o1),
        sub(even[0], o0),
    ]
}

/// Adding this leaves a number rounded in the low bits of a float.
const ROUND: f32 = 12_582_912.0;

/// Adds what `block` stands for to the samples at `to`, `step` apart from one
/// line to the next.
pub fn add_block(block: &Block, to: &mut [u8], step: usize) {
    let mut rows = [[0.0; 8]; 8];
    for (row, (from, scale)) in rows.iter_mut().zip(block.as_chunks::<8>().0.iter().zip(&SCALE)) {
        for i in 0..8 {
            row[i] = from[i] as f32 * scale[i];
        }
    }
    let across = pass(rows);
    for (x, line) in across.iter().enumerate() {
        for (y, v) in line.iter().enumerate() {
            rows[y][x] = *v;
        }
    }
    for (y, line) in pass(rows).iter().enumerate() {
        let Some(to) = to.get_mut(y * step..).and_then(|t| t.first_chunk_mut::<8>()) else { return };
        let mut change = [0i16; 8];
        for i in 0..8 {
            // Out of 16 bits only in damaged streams.
            change[i] = ((line[i] + ROUND).to_bits() as i32).wrapping_sub(ROUND.to_bits() as i32) as i16;
        }
        add_line(to, &change);
    }
}

#[inline(always)]
fn add_line(to: &mut [u8; 8], change: &[i16; 8]) {
    for i in 0..8 {
        to[i] = (to[i] as i16).saturating_add(change[i]).clamp(0, 255) as u8;
    }
}

/// The same for a block with nothing but its mean, eight times as large.
pub fn add_mean(mean: i32, to: &mut [u8], step: usize) {
    let change = ((mean + 4) >> 3) as i16;
    for y in 0..8 {
        let Some(to) = to.get_mut(y * step..).and_then(|t| t.first_chunk_mut::<8>()) else { return };
        add_line(to, &[change; 8]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As the standard defines it.
    fn plain(c: &[i32; 64]) -> [f64; 64] {
        let k = |u: usize| if u == 0 { 0.5f64.sqrt() } else { 1.0 };
        let cos = |x: usize, u: usize| ((2 * x + 1) as f64 * u as f64 * std::f64::consts::PI / 16.0).cos();
        std::array::from_fn(|i| {
            let (y, x) = (i / 8, i % 8);
            let part = |j: usize| k(j % 8) * k(j / 8) * c[j] as f64 * cos(x, j % 8) * cos(y, j / 8);
            let sum: f64 = (0..64).map(part).sum();
            sum / 4.0
        })
    }

    #[test]
    fn as_the_standard_defines_it() {
        let mut seed = 1u32;
        let mut random = |n: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) % n
        };
        for round in 0..2000 {
            let mut c = [0i32; 64];
            for _ in 0..1 + round % 20 {
                c[random(64) as usize] = random(600) as i32 - 300;
            }
            let block: Block = std::array::from_fn(|i| c[i % 8 * 8 + i / 8] as i16);
            let mut got = [100u8; 64];
            add_block(&block, &mut got, 8);
            for (g, want) in got.iter().zip(plain(&c)) {
                let want = (want + 100.0).clamp(0.0, 255.0);
                assert!((*g as f64 - want).abs() < 0.501, "{g} for {want}");
            }
        }
    }

    #[test]
    fn a_mean_alone() {
        for mean in [-900, -5, -4, 3, 4, 5, 12, 900] {
            let mut got = [128u8; 64];
            add_mean(mean, &mut got, 8);
            let want = (128.0 + mean as f64 / 8.0).clamp(0.0, 255.0);
            assert!(got.iter().all(|&g| (g as f64 - want).abs() <= 0.5));
        }
    }
}
