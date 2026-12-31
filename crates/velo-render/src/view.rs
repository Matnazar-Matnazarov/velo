//! How the picture sits in the window (aspect, zoom, turn) and its tone
//! (brightness, contrast, saturation). Plain arithmetic, folded into the
//! shader's uniforms, so none of it costs anything per pixel.

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Aspect {
    /// The whole picture in its own shape, black bars where needed.
    #[default]
    Fit,
    /// Fills the window in its own shape, cutting off the edges.
    Fill,
    /// Fills the window, distorting the picture.
    Stretch,
    /// Shown as if it had this shape (width / height), with bars.
    Ratio(f32),
}

/// Picture adjustments; the default leaves the picture alone.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tone {
    /// Added to every channel, -1..1.
    pub brightness: f32,
    /// Multiplies the distance from mid-grey; 1 = unchanged.
    pub contrast: f32,
    /// Multiplies colourfulness; 0 = grey, 1 = unchanged.
    pub saturation: f32,
}

impl Default for Tone {
    fn default() -> Self {
        Self { brightness: 0.0, contrast: 1.0, saturation: 1.0 }
    }
}

impl Tone {
    /// Applies the adjustments to a YCbCr -> RGB matrix whose fourth column
    /// is a constant.
    pub(crate) fn apply(&self, rows: [[f32; 4]; 3]) -> [[f32; 4]; 3] {
        let (c, s) = (self.contrast, self.contrast * self.saturation);
        rows.map(|[y, u, v, k]| [y * c, u * s, v * s, k * c + self.brightness + 0.5 * (1.0 - c)])
    }

    /// The same adjustments for red, green and blue: rows of a matrix whose
    /// fourth column is a constant.
    pub(crate) fn on_rgb(&self) -> [[f32; 4]; 3] {
        let (c, s) = (self.contrast, self.saturation);
        // The share of every channel in the brightness (BT.709).
        let grey = [0.2126, 0.7152, 0.0722].map(|w| w * (1.0 - s));
        std::array::from_fn(|row| {
            let [r, g, b] = std::array::from_fn(|i| c * (grey[i] + if i == row { s } else { 0.0 }));
            [r, g, b, self.brightness + 0.5 * (1.0 - c)]
        })
    }
}

/// One of the eight ways to lay a picture down: mirrored left to right or not,
/// then turned clockwise by quarters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Turn {
    /// 0 to 3.
    pub quarters: u8,
    pub mirrored: bool,
}

impl Turn {
    pub const RIGHT: Turn = Turn::quarters(1);
    pub const HALF: Turn = Turn::quarters(2);
    pub const LEFT: Turn = Turn::quarters(3);
    /// Left and right change places.
    pub const MIRROR: Turn = Turn { quarters: 0, mirrored: true };
    /// Top and bottom change places.
    pub const FLIP: Turn = Turn { quarters: 2, mirrored: true };

    pub const fn quarters(n: u8) -> Turn {
        Turn { quarters: n % 4, mirrored: false }
    }

    /// This one, and `next` done to what it shows.
    pub fn then(self, next: Turn) -> Turn {
        // Seen in a mirror, a turn goes the other way.
        let mine = if next.mirrored { 4 - self.quarters } else { self.quarters };
        Turn { quarters: (mine + next.quarters) % 4, mirrored: self.mirrored != next.mirrored }
    }

    /// Whether width and height change places.
    pub fn sideways(self) -> bool {
        self.quarters % 2 == 1
    }

    /// Matrix from screen to texture coordinates, both centred on zero with
    /// y pointing down.
    pub(crate) fn matrix(self) -> [f32; 4] {
        let [a, b, c, d] = match self.quarters % 4 {
            0 => [1.0, 0.0, 0.0, 1.0],
            1 => [0.0, 1.0, -1.0, 0.0],
            2 => [-1.0, 0.0, 0.0, -1.0],
            _ => [0.0, -1.0, 1.0, 0.0],
        };
        if self.mirrored { [-a, -b, c, d] } else { [a, b, c, d] }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub aspect: Aspect,
    pub zoom: f32,
    /// Shift of the picture's centre, in window half-sizes (right, up).
    pub pan: (f32, f32),
    pub turn: Turn,
    /// Displayed width of a source pixel divided by its height.
    pub pixel_aspect: f32,
    pub tone: Tone,
}

impl Default for View {
    fn default() -> Self {
        Self { aspect: Aspect::Fit, zoom: 1.0, pan: (0.0, 0.0), turn: Turn::default(), pixel_aspect: 1.0, tone: Tone::default() }
    }
}

/// Picture rectangle in clip space (-1..1 is the window).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Place {
    pub scale: (f32, f32),
    pub shift: (f32, f32),
}

impl View {
    /// Size of the picture as it should look, in source pixels.
    pub fn shown_size(&self, video: (u32, u32)) -> (f32, f32) {
        let (w, h) = (video.0.max(1) as f32 * self.pixel_aspect, video.1.max(1) as f32);
        if self.turn.sideways() { (h, w) } else { (w, h) }
    }

    pub(crate) fn place(&self, video: (u32, u32), window: (u32, u32)) -> Place {
        let window_shape = window.0.max(1) as f32 / window.1.max(1) as f32;
        let own = self.shown_size(video);
        let shape = match self.aspect {
            Aspect::Ratio(r) => r,
            _ => own.0 / own.1,
        };
        // Relative to the window: > 1 means the picture is wider.
        let k = shape / window_shape;
        let (x, y) = match self.aspect {
            Aspect::Stretch => (1.0, 1.0),
            Aspect::Fill => (k.max(1.0), (1.0 / k).max(1.0)),
            Aspect::Fit | Aspect::Ratio(_) => (k.min(1.0), (1.0 / k).min(1.0)),
        };
        let scale = (x * self.zoom, y * self.zoom);
        // Only as far as there is picture outside the window to bring in.
        let limit = |s: f32| (s - 1.0).max(0.0);
        let shift = (
            self.pan.0.clamp(-limit(scale.0), limit(scale.0)),
            self.pan.1.clamp(-limit(scale.1), limit(scale.1)),
        );
        Place { scale, shift }
    }

    /// Moves the picture by a fraction of the window, stopping at its edges.
    pub fn pan_by(&mut self, d: (f32, f32), video: (u32, u32), window: (u32, u32)) {
        self.pan = (self.pan.0 + d.0, self.pan.1 + d.1);
        self.pan = self.place(video, window).shift;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HD: (u32, u32) = (1920, 1080);

    fn near(a: (f32, f32), b: (f32, f32)) {
        assert!((a.0 - b.0).abs() < 1e-3 && (a.1 - b.1).abs() < 1e-3, "{a:?} != {b:?}");
    }

    #[test]
    fn fit_fill_stretch_in_a_square_window() {
        let square = (1000, 1000);
        let v = View::default();
        near(v.place(HD, square).scale, (1.0, 0.5625));
        near(View { aspect: Aspect::Fill, ..v }.place(HD, square).scale, (1.7778, 1.0));
        near(View { aspect: Aspect::Stretch, ..v }.place(HD, square).scale, (1.0, 1.0));
        near(View { aspect: Aspect::Ratio(4.0 / 3.0), ..v }.place(HD, square).scale, (1.0, 0.75));
        near(v.place(HD, (3840, 2160)).scale, (1.0, 1.0));
    }

    #[test]
    fn rotation_swaps_the_sides_after_pixel_shape() {
        let v = View { turn: Turn::RIGHT, ..View::default() };
        near(v.shown_size(HD), (1080.0, 1920.0));
        near(v.place(HD, (1080, 1920)).scale, (1.0, 1.0));
        let dvd = View { turn: Turn::RIGHT, pixel_aspect: 64.0 / 45.0, ..View::default() };
        near(dvd.shown_size((720, 576)), (576.0, 1024.0));
    }

    #[test]
    fn a_clockwise_turn_shows_the_bottom_left_corner_at_the_top_left() {
        near(corner(Turn::default()), (0.0, 0.0));
        near(corner(Turn::RIGHT), (0.0, 1.0));
        near(corner(Turn::HALF), (1.0, 1.0));
        near(corner(Turn::LEFT), (1.0, 0.0));
        near(corner(Turn::MIRROR), (1.0, 0.0));
        near(corner(Turn::FLIP), (0.0, 1.0));
    }

    /// Texture coordinates shown at the top left of the screen.
    fn corner(t: Turn) -> (f32, f32) {
        let m = t.matrix();
        (0.5 - 0.5 * (m[0] + m[1]), 0.5 - 0.5 * (m[2] + m[3]))
    }

    #[test]
    fn turns_add_up_as_they_are_seen() {
        let all = (0..8).map(|i| Turn { quarters: i % 4, mirrored: i > 3 });
        for a in all.clone() {
            for b in all.clone() {
                // Undoing `b` on the screen, then `a`, leads to the picture.
                let ([a0, a1, a2, a3], [b0, b1, b2, b3]) = (a.matrix(), b.matrix());
                let both = [a0 * b0 + a1 * b2, a0 * b1 + a1 * b3, a2 * b0 + a3 * b2, a2 * b1 + a3 * b3];
                assert_eq!(a.then(b).matrix(), both, "{a:?} then {b:?}");
            }
            assert_eq!(a.then(Turn::RIGHT).then(Turn::LEFT), a);
            assert_eq!(a.then(Turn::HALF).then(Turn::HALF), a);
            assert_eq!(a.then(Turn::MIRROR).then(Turn::MIRROR), a);
            assert_eq!(a.then(Turn::FLIP).then(Turn::FLIP), a);
            assert_eq!(a.then(Turn::MIRROR).then(Turn::HALF), a.then(Turn::FLIP));
        }
    }

    #[test]
    fn panning_stops_at_the_picture_edge() {
        let mut v = View::default();
        v.pan_by((0.5, 0.5), HD, HD);
        near(v.pan, (0.0, 0.0));
        v.zoom = 2.0;
        v.pan_by((0.5, 9.0), HD, HD);
        near(v.pan, (0.5, 1.0));
        // Zooming out again brings the picture back to the middle.
        v.zoom = 1.0;
        near(v.place(HD, HD).shift, (0.0, 0.0));
    }

    #[test]
    fn neutral_tone_changes_nothing_and_grey_removes_colour() {
        let rows = [[1.1, 0.0, 1.8, 0.0], [1.1, -0.2, -0.5, 0.0], [1.1, 2.1, 0.0, 0.0]];
        assert_eq!(Tone::default().apply(rows), rows);
        for r in (Tone { saturation: 0.0, ..Tone::default() }).apply(rows) {
            assert_eq!((r[1], r[2]), (0.0, 0.0));
        }
        // Contrast pivots on mid-grey.
        let r = Tone { contrast: 1.5, ..Tone::default() }.apply([[1.0, 0.0, 0.0, 0.0]; 3])[0];
        assert!((r[0] * 0.5 + r[3] - 0.5).abs() < 1e-6);
    }
}
