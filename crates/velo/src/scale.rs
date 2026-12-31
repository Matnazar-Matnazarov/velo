//! Small RGBA copies of decoded pictures, made on the CPU: thumbnails and
//! previews are too few and too small to be worth a trip through the GPU.

use velo_core::{PixelFormat, VideoFrame};

/// Size of the picture as it should look: pixel shape and turn applied.
pub fn shown_size(f: &VideoFrame, quarters: u8, pixel_aspect: f32) -> (f32, f32) {
    let (w, h) = (f.width.max(1) as f32 * pixel_aspect, f.height.max(1) as f32);
    if quarters % 2 == 1 { (h, w) } else { (w, h) }
}

/// The largest size of the same shape with no side longer than `max`; small
/// pictures stay as they are.
pub fn fit((w, h): (f32, f32), max: u32) -> (u32, u32) {
    let k = (max as f32 / w.max(h)).min(1.0);
    (((w * k).round() as u32).clamp(1, max), ((h * k).round() as u32).clamp(1, max))
}

/// Where samples are read: an offset for every step across the result plus one
/// for every step down it. Turning the picture only swaps what the two mean.
struct Steps {
    across: Vec<usize>,
    down: Vec<usize>,
}

/// `part` is the area (x, y, w, h) of the shown picture to use, 0..1; `plane`
/// is the size of the sampled plane and `(dx, dy)` its distance between
/// neighbouring samples and rows.
fn steps(quarters: u8, part: [f32; 4], n: (usize, usize), plane: (usize, usize), (dx, dy): (usize, usize)) -> Steps {
    let along = |from: f32, len: f32, n: usize, size: usize, step: usize, back: bool| {
        (0..n)
            .map(|i| {
                let t = from + len * (i as f32 + 0.5) / n as f32;
                let t = if back { 1.0 - t } else { t };
                ((t * size as f32) as usize).min(size.saturating_sub(1)) * step
            })
            .collect()
    };
    let [x, y, w, h] = part;
    let q = quarters % 4;
    if q.is_multiple_of(2) {
        Steps { across: along(x, w, n.0, plane.0, dx, q == 2), down: along(y, h, n.1, plane.1, dy, q == 2) }
    } else {
        Steps { across: along(x, w, n.0, plane.1, dy, q == 1), down: along(y, h, n.1, plane.0, dx, q == 3) }
    }
}

/// Copies `part` (x, y, w, h in 0..1 of the shown picture) of `f`, turned
/// `quarters` clockwise, into an RGBA image of size `out`. Every pixel is the
/// average of `grid` x `grid` samples.
pub fn rgba(f: &VideoFrame, quarters: u8, part: [f32; 4], out: (u32, u32), grid: usize) -> Vec<u8> {
    match f.format {
        PixelFormat::I420 | PixelFormat::Nv12 => copy(f, quarters, part, out, grid, |p, i| p.get(i).copied().unwrap_or(0)),
        // Ten bits in the low or in the high end of two bytes.
        PixelFormat::I420P10 => copy(f, quarters, part, out, grid, |p, i| match p.get(2 * i..2 * i + 2) {
            Some(b) => (u16::from_le_bytes([b[0], b[1]]) >> 2) as u8,
            None => 0,
        }),
        PixelFormat::P010 => copy(f, quarters, part, out, grid, |p, i| p.get(2 * i + 1).copied().unwrap_or(0)),
    }
}

fn copy(
    f: &VideoFrame,
    quarters: u8,
    part: [f32; 4],
    (ow, oh): (u32, u32),
    grid: usize,
    get: impl Fn(&[u8], usize) -> u8,
) -> Vec<u8> {
    let (ow, oh, grid) = (ow as usize, oh as usize, grid.max(1));
    let (w, h) = (f.width as usize, f.height as usize);
    let bytes = f.format.bytes_per_sample();
    let stride = f.strides.map(|s| s / bytes);
    let luma = steps(quarters, part, (ow * grid, oh * grid), (w, h), (1, stride[0]));
    let semi = f.format.semi_planar();
    let chroma =
        steps(quarters, part, (ow, oh), (w.div_ceil(2), h.div_ceil(2)), (if semi { 2 } else { 1 }, stride[1]));

    let (kr, kb) = f.color.matrix.weights();
    let cube = f.color.cube();
    let kg = 1.0 - kr - kb;
    let (ys, cs, black) = if f.color.full_range { (1.0f32, 1.0f32, 0.0f32) } else { (255.0 / 219.0, 255.0 / 224.0, 16.0) };
    let (rv, bu) = (2.0 * (1.0 - kr) * cs, 2.0 * (1.0 - kb) * cs);
    let (gu, gv) = (bu * kb / kg, rv * kr / kg);
    let share = 1.0 / (grid * grid) as f32;

    let mut px = Vec::with_capacity(ow * oh * 4);
    for oy in 0..oh {
        let rows = &luma.down[oy * grid..(oy + 1) * grid];
        for ox in 0..ow {
            let columns = &luma.across[ox * grid..(ox + 1) * grid];
            let sum: u32 = rows.iter().flat_map(|r| columns.iter().map(move |c| r + c)).map(|i| get(&f.planes[0], i) as u32).sum();
            let y = (sum as f32 * share - black) * ys;
            let c = chroma.down[oy] + chroma.across[ox];
            let (u, v) = if semi {
                (get(&f.planes[1], c), get(&f.planes[1], c + 1))
            } else {
                (get(&f.planes[1], c), get(&f.planes[2], c))
            };
            let (u, v) = (u as f32 - 128.0, v as f32 - 128.0);
            let mut rgb = [y + rv * v, y - gu * u - gv * v, y + bu * u];
            if let Some(cube) = cube {
                rgb = cube.at(rgb.map(|v| v / 255.0)).map(|v| v * 255.0);
            }
            // `as u8` limits to 0..=255.
            let [r, g, b] = rgb.map(|v| (v + 0.5) as u8);
            px.extend_from_slice(&[r, g, b, 255]);
        }
    }
    px
}

#[cfg(test)]
mod tests {
    use super::*;
    use velo_core::{Color, Transfer};

    const ALL: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

    /// 4x2 picture, its left half black and its right half white, grey colour.
    fn halves(format: PixelFormat) -> VideoFrame {
        let row = [16u8, 16, 235, 235];
        let widen = |v: &[u8]| -> Vec<u8> {
            match format {
                PixelFormat::I420P10 => v.iter().flat_map(|&b| ((b as u16) << 2).to_le_bytes()).collect(),
                PixelFormat::P010 => v.iter().flat_map(|&b| ((b as u16) << 8).to_le_bytes()).collect(),
                _ => v.to_vec(),
            }
        };
        let n = format.bytes_per_sample();
        let (planes, strides) = if format.semi_planar() {
            ([widen(&[row, row].concat()), widen(&[128; 4]), Vec::new()], [4 * n, 4 * n, 0])
        } else {
            ([widen(&[row, row].concat()), widen(&[128; 2]), widen(&[128; 2])], [4 * n, 2 * n, 2 * n])
        };
        VideoFrame { pts: 0, width: 4, height: 2, format, color: Color::default(), planes, strides, interlaced: false, gpu: None }
    }

    fn reds(px: &[u8]) -> Vec<u8> {
        px.chunks(4).map(|p| p[0]).collect()
    }

    #[test]
    fn every_format_gives_the_same_picture() {
        for format in [PixelFormat::I420, PixelFormat::Nv12, PixelFormat::I420P10, PixelFormat::P010] {
            let px = rgba(&halves(format), 0, ALL, (2, 1), 2);
            assert_eq!(px, [0, 0, 0, 255, 255, 255, 255, 255], "{format:?}");
        }
    }

    #[test]
    fn turns_clockwise() {
        let f = halves(PixelFormat::I420);
        assert_eq!(reds(&rgba(&f, 1, ALL, (1, 2), 1)), [0, 255], "left goes to the top");
        assert_eq!(reds(&rgba(&f, 2, ALL, (2, 1), 1)), [255, 0]);
        assert_eq!(reds(&rgba(&f, 3, ALL, (1, 2), 1)), [255, 0]);
    }

    #[test]
    fn takes_only_the_part_asked_for() {
        let f = halves(PixelFormat::Nv12);
        assert_eq!(reds(&rgba(&f, 0, [0.5, 0.0, 0.5, 1.0], (2, 1), 1)), [255, 255]);
    }

    #[test]
    fn colours_come_out_right() {
        // 8-bit limited-range BT.709 red.
        let mut f = halves(PixelFormat::I420);
        f.planes = [vec![63; 8], vec![102; 2], vec![240; 2]];
        let px = rgba(&f, 0, ALL, (1, 1), 1);
        assert!(px[0] >= 252 && px[1] <= 3 && px[2] <= 3, "{px:?}");
    }

    #[test]
    fn hdr_is_brought_to_the_screen() {
        let mut f = halves(PixelFormat::I420);
        f.color = Color { transfer: Transfer::Pq, wide: true, matrix: velo_core::ColorSpace::Bt2020, full_range: false };
        // The white of a page, 203 cd/m², is a middling number in PQ but
        // nearly as bright as an ordinary screen gets.
        f.planes = [vec![16 + (0.58 * 219.0) as u8; 8], vec![128; 2], vec![128; 2]];
        let px = rgba(&f, 0, ALL, (1, 1), 1);
        assert!(px[0] > 200 && px[0].abs_diff(px[1]) <= 1 && px[1].abs_diff(px[2]) <= 1, "{px:?}");
    }

    #[test]
    fn sizes() {
        assert_eq!(fit((1920.0, 1080.0), 512), (512, 288));
        assert_eq!(fit((1080.0, 1920.0), 512), (288, 512));
        assert_eq!(fit((100.0, 50.0), 512), (100, 50));
        assert_eq!(shown_size(&halves(PixelFormat::I420), 1, 1.0), (2.0, 4.0));
    }
}
