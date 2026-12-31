//! Shapes made of curves, and how much of every pixel they cover: filled,
//! grown to an outline, or blurred.

use std::ops::{Add, Mul, Sub};

/// Curves are drawn with lines that stay this close to them, in pixels.
const CLOSE: f32 = 0.05;
/// From this many pixels on it pays to keep account of what a pen has covered.
const WIDE: f32 = 16.0;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

pub const fn point(x: f32, y: f32) -> Point {
    Point { x, y }
}

impl Add for Point {
    type Output = Point;
    fn add(self, o: Point) -> Point {
        point(self.x + o.x, self.y + o.y)
    }
}

impl Sub for Point {
    type Output = Point;
    fn sub(self, o: Point) -> Point {
        point(self.x - o.x, self.y - o.y)
    }
}

impl Mul<f32> for Point {
    type Output = Point;
    fn mul(self, k: f32) -> Point {
        point(self.x * k, self.y * k)
    }
}

/// Closed outlines made of lines. Where they run the same way round, one lies
/// on the other; the other way round, it is a hole.
#[derive(Clone, Debug, Default)]
pub struct Shape {
    points: Vec<Point>,
    /// Where in `points` each outline ends.
    ends: Vec<usize>,
}

impl Shape {
    pub fn move_to(&mut self, p: Point) {
        self.close();
        self.points.push(p);
    }

    pub fn line_to(&mut self, p: Point) {
        self.points.push(p);
    }

    fn last(&self) -> Point {
        self.points.last().copied().unwrap_or_default()
    }

    pub fn quad_to(&mut self, b: Point, c: Point) {
        let a = self.last();
        let bend = a - b * 2.0 + c;
        let n = pieces(0.25 * bend.x.hypot(bend.y));
        for i in 1..=n {
            let t = i as f32 / n as f32;
            let u = 1.0 - t;
            self.points.push(a * (u * u) + b * (2.0 * u * t) + c * (t * t));
        }
    }

    pub fn curve_to(&mut self, b: Point, c: Point, d: Point) {
        let a = self.last();
        let (p, q) = (a - b * 2.0 + c, b - c * 2.0 + d);
        let n = pieces(0.75 * p.x.hypot(p.y).max(q.x.hypot(q.y)));
        for i in 1..=n {
            let t = i as f32 / n as f32;
            let u = 1.0 - t;
            self.points
                .push(a * (u * u * u) + b * (3.0 * u * u * t) + c * (3.0 * u * t * t) + d * (t * t * t));
        }
    }

    pub fn close(&mut self) {
        let start = self.ends.last().copied().unwrap_or(0);
        if self.points.len() > start {
            self.ends.push(self.points.len());
        }
    }

    /// A box with round corners.
    pub fn add_box(&mut self, [x0, y0, x1, y1]: [f32; 4], radius: f32) {
        let r = radius.min((x1 - x0) / 2.0).min((y1 - y0) / 2.0).max(0.0);
        // How far the handles of a curve are from its ends to look round.
        let k = r * 0.4477;
        self.move_to(point(x0 + r, y0));
        for (corner, along, on) in [
            (point(x1, y0), point(1.0, 0.0), point(0.0, 1.0)),
            (point(x1, y1), point(0.0, 1.0), point(-1.0, 0.0)),
            (point(x0, y1), point(-1.0, 0.0), point(0.0, -1.0)),
            (point(x0, y0), point(0.0, -1.0), point(1.0, 0.0)),
        ] {
            self.line_to(corner - along * r);
            if r > 0.0 {
                self.curve_to(corner - along * k, corner + on * k, corner + on * r);
            }
        }
        self.close();
    }

    /// This one, running the way round that most of `other` does.
    pub fn like(mut self, other: &Shape) -> Shape {
        let turns = |s: &Shape| s.lines().map(|(a, b)| a.x * b.y - b.x * a.y).sum::<f32>();
        if turns(&self) * turns(other) < 0.0 {
            // Every outline, not all of them together, begins at its end.
            let starts = std::iter::once(0).chain(self.ends.iter().copied()).collect::<Vec<_>>();
            for (from, to) in starts.into_iter().zip(&self.ends) {
                self.points[from..*to].reverse();
            }
        }
        self
    }

    pub fn append(&mut self, other: &Shape) {
        self.close();
        let start = self.points.len();
        self.points.extend_from_slice(&other.points);
        self.ends.extend(other.ends.iter().map(|e| e + start));
    }

    /// Moves every point.
    pub fn map(&mut self, f: impl Fn(Point) -> Point) {
        for p in &mut self.points {
            *p = f(*p);
        }
    }

    /// Left, top, right and bottom; `None` for nothing.
    pub fn bounds(&self) -> Option<[f32; 4]> {
        let first = *self.points.first()?;
        Some(self.points.iter().fold([first.x, first.y, first.x, first.y], |b, p| {
            [b[0].min(p.x), b[1].min(p.y), b[2].max(p.x), b[3].max(p.y)]
        }))
    }

    fn lines(&self) -> impl Iterator<Item = (Point, Point)> + '_ {
        let starts = std::iter::once(0).chain(self.ends.iter().copied());
        starts.zip(self.ends.iter().copied()).flat_map(|(from, to)| {
            let all = &self.points[from..to];
            all.iter().copied().zip(all.iter().copied().cycle().skip(1))
        })
    }
}

/// Into how many lines a curve is cut that is this far from its chord.
fn pieces(far: f32) -> usize {
    ((far / CLOSE).sqrt().ceil() as usize).clamp(1, 64)
}

/// A part of the screen in whole pixels: left, top, right and bottom.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Area {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl Area {
    /// The pixels that `bounds`, `more` larger on every side, touch.
    pub fn around(b: [f32; 4], more: (f32, f32)) -> Area {
        Area {
            x0: (b[0] - more.0).floor() as i32,
            y0: (b[1] - more.1).floor() as i32,
            x1: (b[2] + more.0).ceil() as i32,
            y1: (b[3] + more.1).ceil() as i32,
        }
    }

    pub fn within(self, o: Area) -> Area {
        Area {
            x0: self.x0.max(o.x0),
            y0: self.y0.max(o.y0),
            x1: self.x1.min(o.x1),
            y1: self.y1.min(o.y1),
        }
    }

    pub fn with(self, o: Area) -> Area {
        if self.is_empty() {
            return o;
        }
        if o.is_empty() {
            return self;
        }
        Area {
            x0: self.x0.min(o.x0),
            y0: self.y0.min(o.y0),
            x1: self.x1.max(o.x1),
            y1: self.y1.max(o.y1),
        }
    }

    pub fn moved(self, x: i32, y: i32) -> Area {
        Area {
            x0: self.x0 + x,
            y0: self.y0 + y,
            x1: self.x1 + x,
            y1: self.y1 + y,
        }
    }

    pub fn is_empty(self) -> bool {
        self.x0 >= self.x1 || self.y0 >= self.y1
    }

    pub fn width(self) -> usize {
        (self.x1 - self.x0).max(0) as usize
    }

    pub fn height(self) -> usize {
        (self.y1 - self.y0).max(0) as usize
    }
}

/// How much of every pixel of an area is covered, from 0 to 1.
#[derive(Clone, Debug)]
pub struct Cover {
    pub area: Area,
    pub on: Vec<f32>,
}

impl Cover {
    pub fn none(area: Area) -> Cover {
        Cover {
            area,
            on: vec![0.0; area.width() * area.height()],
        }
    }

    /// Covers what is inside `shape` as well.
    pub fn fill(&mut self, shape: &Shape) {
        let Some(b) = shape.bounds() else { return };
        let area = Area::around(b, (0.0, 0.0)).within(self.area);
        if area.is_empty() {
            return;
        }
        // Every line says how much more is covered to its right; the sum along
        // a row is then how much is covered.
        let (w, h) = (area.width(), area.height());
        let mut more = vec![0.0f32; (w + 2) * h];
        let corner = point(area.x0 as f32, area.y0 as f32);
        for (a, b) in shape.lines() {
            right_of(&mut more, (w, h), a - corner, b - corner);
        }
        for (row, more) in more.chunks_exact(w + 2).enumerate() {
            let start = (area.y0 - self.area.y0) as usize + row;
            let start = start * self.area.width() + (area.x0 - self.area.x0) as usize;
            let mut sum = 0.0;
            for (on, more) in self.on[start..start + w].iter_mut().zip(more) {
                sum += more;
                let new = sum.abs().min(1.0);
                *on += new - *on * new;
            }
        }
    }

    /// Covers what is within `by` pixels of the edge of `shape`.
    pub fn stroke(&mut self, shape: &Shape, by: (f32, f32)) {
        let by = (by.0.max(0.01), by.1.max(0.01));
        let most = by.0.max(by.1);
        // Measured where the wide and the high side of the pen are the same.
        let (kx, ky) = (most / by.0, most / by.1);
        let reach = most + 0.5;
        let (rx, ry) = (reach / kx, reach / ky);
        let Some(b) = shape.bounds() else { return };
        let area = Area::around(b, (rx, ry)).within(self.area);
        if area.is_empty() {
            return;
        }
        let (w, h) = (area.width(), area.height());
        let mut far = vec![reach * reach; w * h];
        // The part of every row that is covered without doubt. A wide pen would
        // otherwise go over all of it again for every line.
        let mut sure = vec![(0, 0); h];
        let inside = most - 0.5;
        // Pixels are asked at their middle.
        let corner = point(area.x0 as f32 + 0.5, area.y0 as f32 + 0.5);
        for (a, b) in shape.lines() {
            let (a, b) = (a - corner, b - corner);
            let d = b - a;
            let (sx, sy) = (d.x * kx, d.y * ky);
            let long = 1.0 / (sx * sx + sy * sy).max(1e-12);
            let y0 = (a.y.min(b.y) - ry).ceil().max(0.0) as usize;
            let y1 = (a.y.max(b.y) + ry).floor().min(h as f32 - 1.0);
            if y1 < 0.0 {
                continue;
            }
            for y in y0..=y1 as usize {
                // Only the part of the line that is near this row matters.
                let at = |y: f32| {
                    if d.y == 0.0 {
                        0.0
                    } else {
                        ((y - a.y) / d.y).clamp(0.0, 1.0)
                    }
                };
                let (t0, t1) = if d.y == 0.0 {
                    (0.0, 1.0)
                } else {
                    (at(y as f32 - ry), at(y as f32 + ry))
                };
                let (xa, xb) = (a.x + d.x * t0, a.x + d.x * t1);
                let x0 = (xa.min(xb) - rx).ceil().max(0.0);
                let x1 = (xa.max(xb) + rx).floor().min(w as f32 - 1.0);
                if x1 < x0 {
                    continue;
                }
                let py = (y as f32 - a.y) * ky;
                let (x0, x1) = (x0 as usize, x1 as usize + 1);
                let sure = &mut sure[y];
                if inside > WIDE && py.abs() < inside {
                    let half = (inside * inside - py * py).sqrt() / kx;
                    let from = (a.x - half).ceil().clamp(0.0, w as f32) as usize;
                    let to = ((a.x + half).floor() + 1.0).clamp(0.0, w as f32) as usize;
                    if from <= sure.1 && sure.0 <= to && sure.0 < sure.1 {
                        *sure = (from.min(sure.0), to.max(sure.1));
                    } else if to.saturating_sub(from) > sure.1 - sure.0 {
                        *sure = (from, to);
                    }
                }
                for (x0, x1) in [(x0, x1.min(sure.0)), (x0.max(sure.1), x1)] {
                    if x0 >= x1 {
                        continue;
                    }
                    // Counted with 32 bits, or it would not go four at a time.
                    for (i, far) in (x0 as i32..).zip(&mut far[y * w + x0..y * w + x1]) {
                        let px = (i as f32 - a.x) * kx;
                        let t = ((px * sx + py * sy) * long).clamp(0.0, 1.0);
                        let (ex, ey) = (px - sx * t, py - sy * t);
                        let new = ex * ex + ey * ey;
                        *far = if new < *far { new } else { *far };
                    }
                }
            }
        }
        for (y, sure) in sure.into_iter().enumerate() {
            far[y * w + sure.0..y * w + sure.1].fill(0.0);
            let start = ((area.y0 - self.area.y0) as usize + y) * self.area.width() + (area.x0 - self.area.x0) as usize;
            for (on, far) in self.on[start..start + w].iter_mut().zip(&far[y * w..]) {
                *on = on.max((reach - far.sqrt()).clamp(0.0, 1.0));
            }
        }
    }

    /// Softens the edges like a Gaussian of this width.
    pub fn blur(&mut self, sigma: f32) {
        if sigma < 0.1 || self.on.is_empty() {
            return;
        }
        // Three boxes in a row look the same and take as long for any width.
        // The outermost weigh less than the rest to get any width.
        let v = sigma * sigma / 3.0;
        let l = (((12.0 * v + 1.0).sqrt() - 1.0) / 2.0).floor();
        let edge = (2.0 * l + 1.0) * (l * (l + 1.0) - 3.0 * v) / (6.0 * (v - (l + 1.0) * (l + 1.0)));
        // Rows are added to rows, which goes many pixels at a time. For the
        // other direction the picture lies down.
        let (w, h) = (self.area.width(), self.area.height());
        let mut other = vec![0.0f32; w * h];
        average(&mut self.on, &mut other, w, l as usize, edge);
        lie_down(&self.on, &mut other, w);
        average(&mut other, &mut self.on, h, l as usize, edge);
        lie_down(&other, &mut self.on, h);
    }

    /// How far a blur reaches.
    pub fn reach(sigma: f32) -> f32 {
        if sigma < 0.1 { 0.0 } else { (sigma * 3.0).ceil() + 1.0 }
    }

    /// Row `y` of the screen from `x0` to `x1`, which have to be inside.
    pub fn row(&self, y: i32, x0: i32, x1: i32) -> &[f32] {
        let start = (y - self.area.y0) as usize * self.area.width();
        &self.on[start + (x0 - self.area.x0) as usize..start + (x1 - self.area.x0) as usize]
    }
}

/// Adds the line from `a` to `b` to the rows of `more`, which are two longer
/// than what is looked at is wide.
fn right_of(more: &mut [f32], (w, h): (usize, usize), a: Point, b: Point) {
    if a.y == b.y {
        return;
    }
    let (sign, a, b) = if a.y < b.y { (1.0, a, b) } else { (-1.0, b, a) };
    if b.y <= 0.0 || a.y >= h as f32 {
        return;
    }
    let slope = (b.x - a.x) / (b.y - a.y);
    let first = a.y.max(0.0);
    let mut x = a.x + (first - a.y) * slope;
    let last = (b.y.ceil() as usize).min(h);
    for y in first as usize..last {
        let high = (y as f32 + 1.0).min(b.y) - (y as f32).max(first);
        let next = x + slope * high;
        let d = high * sign;
        let (x0, x1) = if x < next { (x, next) } else { (next, x) };
        let (x0, x1) = (x0.clamp(0.0, w as f32), x1.clamp(0.0, w as f32));
        x = next;
        let row = &mut more[y * (w + 2)..(y + 1) * (w + 2)];
        let left = x0.floor();
        let (i, end) = (left as usize, x1.ceil() as usize);
        if end <= i + 1 {
            // Within one pixel.
            let part = 0.5 * (x0 + x1) - left;
            row[i] += d * (1.0 - part);
            row[i + 1] += d * part;
            continue;
        }
        // Across several: a corner at both ends, equal parts between them.
        let step = 1.0 / (x1 - x0);
        let from = 1.0 - (x0 - left);
        let to = x1 - x1.ceil() + 1.0;
        let first = 0.5 * step * from * from;
        let mut before = first;
        row[i] += d * first;
        for (k, more) in row[i + 1..end - 1].iter_mut().enumerate() {
            let sum = step * (from + 0.5 + k as f32);
            *more += d * (sum - before);
            before = sum;
        }
        let sum = 1.0 - 0.5 * step * to * to;
        row[end - 1] += d * (sum - before);
        row[end] += d * (1.0 - sum);
    }
}

/// Three times, every value becomes the average of the `l` ones above and below
/// it, and `edge` times the ones after those. Rows are `w` long; `other` is
/// only room to work in.
fn average(v: &mut [f32], other: &mut [f32], w: usize, l: usize, edge: f32) {
    let none = vec![0.0f32; w];
    let scale = 1.0 / (2.0 * l as f32 + 1.0 + 2.0 * edge);
    let mut sum = vec![0.0f32; w];
    for _ in 0..3 {
        other.copy_from_slice(v);
        let row = |y: Option<usize>| y.and_then(|y| other.get(y * w..(y + 1) * w)).unwrap_or(&none);
        sum.fill(0.0);
        for y in 0..=l {
            sum.iter_mut().zip(row(Some(y))).for_each(|(s, v)| *s += v);
        }
        for (y, out) in v.chunks_exact_mut(w).enumerate() {
            // All of one length, which is not checked for every pixel then.
            let (before, first) = (&row(y.checked_sub(l + 1))[..w], &row(y.checked_sub(l))[..w]);
            let (after, sum, out) = (&row(Some(y + l + 1))[..w], &mut sum[..w], &mut out[..w]);
            for i in 0..w {
                out[i] = ((sum[i] + edge * (before[i] + after[i])) * scale).max(0.0);
                sum[i] += after[i] - first[i];
            }
        }
    }
}

/// Rows of `from`, which are `w` long, become columns.
fn lie_down(from: &[f32], to: &mut [f32], w: usize) {
    const SIDE: usize = 16;
    let h = from.len() / w;
    // In small squares, so that all of one is at hand.
    for y0 in (0..h).step_by(SIDE) {
        for x0 in (0..w).step_by(SIDE) {
            for y in y0..(y0 + SIDE).min(h) {
                for x in x0..(x0 + SIDE).min(w) {
                    to[x * h + y] = from[y * w + x];
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(w: i32, h: i32) -> Area {
        Area {
            x0: 0,
            y0: 0,
            x1: w,
            y1: h,
        }
    }

    fn sum(c: &Cover) -> f32 {
        c.on.iter().sum()
    }

    fn round(cx: f32, cy: f32, r: f32) -> Shape {
        let mut s = Shape::default();
        s.add_box([cx - r, cy - r, cx + r, cy + r], r);
        s
    }

    #[test]
    fn as_much_is_covered_as_the_shape_is_large() {
        let mut c = Cover::none(area(40, 40));
        c.fill(&round(20.3, 19.8, 11.4));
        assert!(
            (sum(&c) - std::f32::consts::PI * 11.4 * 11.4).abs() < 2.0,
            "{}",
            sum(&c)
        );
        assert!(c.on.iter().all(|v| (0.0..=1.0).contains(v)));
        // Half a pixel at the sides, all of it in the middle.
        let (mut s, mut c) = (Shape::default(), Cover::none(area(6, 3)));
        s.add_box([1.5, 1.0, 4.5, 2.0], 0.0);
        c.fill(&s);
        assert_eq!(c.on[6..12], [0.0, 0.5, 1.0, 1.0, 0.5, 0.0]);
        assert_eq!(c.on[..6], [0.0; 6]);
    }

    #[test]
    fn what_is_cut_off_does_not_change_the_rest() {
        let shape = round(3.0, 9.0, 12.0);
        let (mut all, mut part) = (
            Cover::none(Area {
                x0: -20,
                y0: -20,
                x1: 40,
                y1: 40,
            }),
            Cover::none(area(10, 8)),
        );
        all.fill(&shape);
        part.fill(&shape);
        for y in 0..8 {
            for (a, b) in all.row(y, 0, 10).iter().zip(part.row(y, 0, 10)) {
                assert!((a - b).abs() < 0.01, "{a} {b}");
            }
        }
    }

    #[test]
    fn holes_are_not_filled() {
        let mut ring = round(20.0, 20.0, 15.0);
        let mut hole = round(20.0, 20.0, 8.0);
        hole.points.reverse();
        ring.append(&hole);
        let mut c = Cover::none(area(40, 40));
        c.fill(&ring);
        assert!((sum(&c) - std::f32::consts::PI * (225.0 - 64.0)).abs() < 3.0);
        assert_eq!(c.on[20 * 40 + 20], 0.0);
    }

    #[test]
    fn an_outline_grows_the_shape() {
        for by in [(1.0, 1.0), (4.0, 4.0), (6.0, 2.0)] {
            let mut s = Shape::default();
            s.add_box([20.0, 20.0, 40.0, 30.0], 0.0);
            let mut c = Cover::none(area(60, 50));
            c.fill(&s);
            c.stroke(&s, by);
            // The box, four sides, and a round corner at each.
            let want = 200.0 + 2.0 * (20.0 * by.1 + 10.0 * by.0) + std::f32::consts::PI * by.0 * by.1;
            assert!((sum(&c) - want).abs() < 4.0, "{by:?}: {} not {want}", sum(&c));
        }
    }

    #[test]
    fn a_wide_pen_covers_what_is_near_enough() {
        // Two rings apart from each other, and pens from thin to larger than
        // all there is.
        let mut s = Shape::default();
        for (x, y) in [(45.0, 60.0), (130.0, 70.0)] {
            s.move_to(point(x + 20.0, y));
            for i in 1..=24 {
                let a = i as f32 / 24.0 * std::f32::consts::TAU;
                s.line_to(point(x + 20.0 * a.cos(), y + 14.0 * a.sin()));
            }
            s.close();
        }
        for by in [(3.0f32, 3.0f32), (9.0, 9.0), (25.0, 25.0), (30.0, 12.0), (500.0, 500.0)] {
            let mut c = Cover::none(area(180, 140));
            c.stroke(&s, by);
            let most = by.0.max(by.1);
            let k = point(most / by.0, most / by.1);
            for (i, on) in c.on.iter().enumerate() {
                let p = point((i % 180) as f32 + 0.5, (i / 180) as f32 + 0.5);
                let far = s.lines().map(|(a, b)| {
                    let (d, q) = (b - a, p - a);
                    let (d, q) = (point(d.x * k.x, d.y * k.y), point(q.x * k.x, q.y * k.y));
                    let t = ((q.x * d.x + q.y * d.y) / (d.x * d.x + d.y * d.y).max(1e-12)).clamp(0.0, 1.0);
                    (q.x - d.x * t).hypot(q.y - d.y * t)
                });
                let want = (most + 0.5 - far.fold(f32::MAX, f32::min)).clamp(0.0, 1.0);
                assert!((on - want).abs() < 0.02, "{by:?} {p:?}: {on} not {want}");
            }
        }
    }

    #[test]
    fn a_long_slanted_line_has_one_width() {
        let mut s = Shape::default();
        s.move_to(point(5.0, 5.0));
        s.line_to(point(95.0, 50.0));
        s.close();
        let mut c = Cover::none(area(100, 60));
        c.stroke(&s, (3.0, 3.0));
        let want = 90f32.hypot(45.0) * 6.0 + std::f32::consts::PI * 9.0;
        assert!((sum(&c) - want).abs() < 6.0, "{} not {want}", sum(&c));
    }

    #[test]
    fn a_blur_keeps_the_light_and_has_the_width_asked_for() {
        for sigma in [0.4f32, 1.0, 2.7, 8.0] {
            let mut c = Cover::none(area(101, 101));
            c.on[50 * 101 + 50] = 1.0;
            c.blur(sigma);
            assert!((sum(&c) - 1.0).abs() < 0.01);
            let wide: f32 = (0..101 * 101)
                .map(|i| c.on[i] * ((i % 101) as f32 - 50.0).powi(2))
                .sum();
            assert!(
                (wide.sqrt() - sigma).abs() < 0.05 * sigma,
                "{} not {sigma}",
                wide.sqrt()
            );
        }
    }
}
