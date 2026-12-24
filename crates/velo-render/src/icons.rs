//! The icons of the interface, drawn on a 24 x 24 grid from strokes and
//! filled shapes, and turned into bitmaps at exactly the size they are shown.
//! They live in the glyph atlas next to the letters.

/// Width of a stroke on the 24 x 24 grid.
const PEN: f32 = 1.9;
const GRID: f32 = 24.0;

type Point = (f32, f32);

#[derive(Clone, Copy)]
enum Shape {
    /// A line through these points.
    Line(&'static [Point]),
    /// Part of a circle: centre, radius, from and to in degrees, clockwise
    /// starting at three o'clock.
    Arc(f32, f32, f32, f32, f32),
    /// Outline of a box with rounded corners: x, y, w, h, radius.
    Frame(f32, f32, f32, f32, f32),
    /// Filled polygon, its corners rounded by this radius (which makes it
    /// that much bigger).
    Fill(&'static [Point], f32),
    Dot(f32, f32, f32),
}

use Shape::{Arc, Dot, Fill, Frame, Line};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Icon {
    Play,
    Pause,
    Previous,
    Next,
    Back,
    Forward,
    VolumeHigh,
    VolumeLow,
    VolumeNone,
    Muted,
    Subtitles,
    List,
    Settings,
    Camera,
    Fullscreen,
    Windowed,
    Minimize,
    Maximize,
    Close,
    /// On with the next one; stop after the last.
    InOrder,
    Repeat,
    RepeatOne,
    StopAtEnd,
    Shuffle,
    Folder,
    Range,
    Info,
    Keyboard,
    Speed,
    Picture,
    More,
    TurnRight,
    TurnLeft,
    HalfTurn,
    MirrorSides,
    MirrorTop,
    ZoomIn,
    ZoomOut,
    Check,
}

impl Icon {
    pub const ALL: [Icon; 39] = [
        Icon::Play,
        Icon::Pause,
        Icon::Previous,
        Icon::Next,
        Icon::Back,
        Icon::Forward,
        Icon::VolumeHigh,
        Icon::VolumeLow,
        Icon::VolumeNone,
        Icon::Muted,
        Icon::Subtitles,
        Icon::List,
        Icon::Settings,
        Icon::Camera,
        Icon::Fullscreen,
        Icon::Windowed,
        Icon::Minimize,
        Icon::Maximize,
        Icon::Close,
        Icon::InOrder,
        Icon::Repeat,
        Icon::RepeatOne,
        Icon::StopAtEnd,
        Icon::Shuffle,
        Icon::Folder,
        Icon::Range,
        Icon::Info,
        Icon::Keyboard,
        Icon::Speed,
        Icon::Picture,
        Icon::More,
        Icon::TurnRight,
        Icon::TurnLeft,
        Icon::HalfTurn,
        Icon::MirrorSides,
        Icon::MirrorTop,
        Icon::ZoomIn,
        Icon::ZoomOut,
        Icon::Check,
    ];

    /// Its place among the letters: the private use area of Unicode.
    pub(crate) fn letter(self) -> char {
        char::from_u32(0xE000 + self as u32).expect("in the private use area")
    }

    pub(crate) fn of_letter(c: char) -> Option<Icon> {
        Self::ALL.get((c as usize).checked_sub(0xE000)?).copied()
    }

    fn shapes(self) -> &'static [Shape] {
        const SPEAKER: Shape =
            Fill(&[(4.0, 10.0), (7.2, 10.0), (11.5, 6.2), (11.5, 17.8), (7.2, 14.0), (4.0, 14.0)], 0.8);
        // Two half loops, each with an arrowhead.
        const LOOP: [Shape; 6] = [
            Line(&[(5.0, 11.0), (5.0, 9.5)]),
            Arc(8.0, 9.5, 3.0, 180.0, 270.0),
            Line(&[(8.0, 6.5), (19.0, 6.5)]),
            Line(&[(19.0, 13.0), (19.0, 14.5)]),
            Arc(16.0, 14.5, 3.0, 0.0, 90.0),
            Line(&[(16.0, 17.5), (5.0, 17.5)]),
        ];
        match self {
            Icon::Play => &[Fill(&[(8.5, 6.2), (18.0, 12.0), (8.5, 17.8)], 1.3)],
            Icon::Pause => &[
                Fill(&[(7.9, 6.4), (9.1, 6.4), (9.1, 17.6), (7.9, 17.6)], 1.2),
                Fill(&[(14.9, 6.4), (16.1, 6.4), (16.1, 17.6), (14.9, 17.6)], 1.2),
            ],
            Icon::Previous => {
                &[Fill(&[(17.4, 7.3), (17.4, 16.7), (10.0, 12.0)], 1.1), Line(&[(6.6, 6.8), (6.6, 17.2)])]
            }
            Icon::Next => &[Fill(&[(6.6, 7.3), (14.0, 12.0), (6.6, 16.7)], 1.1), Line(&[(17.4, 6.8), (17.4, 17.2)])],
            // A turn with an arrowhead at the top; the seconds go inside.
            Icon::Back => &[Arc(12.0, 13.0, 8.0, -90.0, 205.0), Line(&[(14.8, 1.9), (11.6, 5.0), (14.8, 8.1)])],
            Icon::Forward => &[Arc(12.0, 13.0, 8.0, -25.0, 270.0), Line(&[(9.2, 1.9), (12.4, 5.0), (9.2, 8.1)])],
            Icon::VolumeHigh => &[SPEAKER, Arc(11.5, 12.0, 4.4, -42.0, 42.0), Arc(11.5, 12.0, 8.2, -45.0, 45.0)],
            Icon::VolumeLow => &[SPEAKER, Arc(11.5, 12.0, 4.4, -42.0, 42.0)],
            Icon::VolumeNone => &[SPEAKER],
            Icon::Muted => &[SPEAKER, Line(&[(15.4, 9.6), (20.2, 14.4)]), Line(&[(20.2, 9.6), (15.4, 14.4)])],
            Icon::Subtitles => &[
                Frame(3.0, 5.0, 18.0, 14.0, 3.0),
                Line(&[(6.8, 11.6), (10.2, 11.6)]),
                Line(&[(13.6, 11.6), (17.2, 11.6)]),
                Line(&[(6.8, 15.2), (13.4, 15.2)]),
                Line(&[(16.4, 15.2), (17.2, 15.2)]),
            ],
            Icon::List => &[
                Line(&[(4.0, 6.5), (20.0, 6.5)]),
                Line(&[(4.0, 12.0), (11.0, 12.0)]),
                Line(&[(4.0, 17.5), (11.0, 17.5)]),
                Fill(&[(15.4, 11.8), (20.0, 14.8), (15.4, 17.8)], 0.8),
            ],
            Icon::Settings => &[
                Arc(12.0, 12.0, 6.1, 0.0, 360.0),
                Arc(12.0, 12.0, 2.5, 0.0, 360.0),
                Line(&[(12.0, 5.4), (12.0, 3.4)]),
                Line(&[(12.0, 18.6), (12.0, 20.6)]),
                Line(&[(5.4, 12.0), (3.4, 12.0)]),
                Line(&[(18.6, 12.0), (20.6, 12.0)]),
                Line(&[(7.33, 7.33), (5.92, 5.92)]),
                Line(&[(16.67, 16.67), (18.08, 18.08)]),
                Line(&[(16.67, 7.33), (18.08, 5.92)]),
                Line(&[(7.33, 16.67), (5.92, 18.08)]),
            ],
            Icon::Camera => &[
                Frame(3.0, 7.2, 18.0, 12.3, 2.8),
                Line(&[(8.2, 7.2), (9.6, 4.8), (14.4, 4.8), (15.8, 7.2)]),
                Arc(12.0, 13.2, 3.1, 0.0, 360.0),
            ],
            Icon::Fullscreen => &[
                Line(&[(4.5, 9.0), (4.5, 4.5), (9.0, 4.5)]),
                Line(&[(15.0, 4.5), (19.5, 4.5), (19.5, 9.0)]),
                Line(&[(19.5, 15.0), (19.5, 19.5), (15.0, 19.5)]),
                Line(&[(9.0, 19.5), (4.5, 19.5), (4.5, 15.0)]),
            ],
            Icon::Windowed => &[
                Line(&[(9.0, 4.5), (9.0, 9.0), (4.5, 9.0)]),
                Line(&[(19.5, 9.0), (15.0, 9.0), (15.0, 4.5)]),
                Line(&[(15.0, 19.5), (15.0, 15.0), (19.5, 15.0)]),
                Line(&[(4.5, 15.0), (9.0, 15.0), (9.0, 19.5)]),
            ],
            Icon::Minimize => &[Line(&[(6.0, 12.0), (18.0, 12.0)])],
            Icon::Maximize => &[Frame(6.2, 6.2, 11.6, 11.6, 2.0)],
            Icon::Close => &[Line(&[(6.6, 6.6), (17.4, 17.4)]), Line(&[(17.4, 6.6), (6.6, 17.4)])],
            Icon::InOrder => &[Line(&[(4.0, 12.0), (19.4, 12.0)]), Line(&[(14.4, 7.0), (19.4, 12.0), (14.4, 17.0)])],
            Icon::Repeat => {
                const {
                    &[
                        LOOP[0],
                        LOOP[1],
                        LOOP[2],
                        LOOP[3],
                        LOOP[4],
                        LOOP[5],
                        Line(&[(16.0, 3.5), (19.0, 6.5), (16.0, 9.5)]),
                        Line(&[(8.0, 14.5), (5.0, 17.5), (8.0, 20.5)]),
                    ]
                }
            }
            Icon::RepeatOne => {
                const {
                    &[
                        LOOP[0],
                        LOOP[1],
                        LOOP[2],
                        LOOP[3],
                        LOOP[4],
                        LOOP[5],
                        Line(&[(16.0, 3.5), (19.0, 6.5), (16.0, 9.5)]),
                        Line(&[(8.0, 14.5), (5.0, 17.5), (8.0, 20.5)]),
                        Line(&[(10.9, 10.6), (12.4, 9.7), (12.4, 14.3)]),
                    ]
                }
            }
            Icon::StopAtEnd => &[
                Line(&[(3.6, 12.0), (15.6, 12.0)]),
                Line(&[(11.0, 7.4), (15.6, 12.0), (11.0, 16.6)]),
                Line(&[(20.0, 5.6), (20.0, 18.4)]),
            ],
            Icon::Shuffle => &[
                Line(&[(3.6, 17.0), (7.0, 17.0), (15.0, 7.0), (20.0, 7.0)]),
                Line(&[(3.6, 7.0), (7.0, 7.0), (9.2, 9.8)]),
                Line(&[(12.8, 14.2), (15.0, 17.0), (20.0, 17.0)]),
                Line(&[(17.4, 4.4), (20.0, 7.0), (17.4, 9.6)]),
                Line(&[(17.4, 14.4), (20.0, 17.0), (17.4, 19.6)]),
            ],
            Icon::Folder => &[Line(&[
                (3.6, 17.6),
                (3.6, 6.2),
                (4.6, 5.2),
                (9.2, 5.2),
                (11.4, 7.8),
                (19.4, 7.8),
                (20.4, 8.8),
                (20.4, 17.6),
                (19.4, 18.8),
                (4.6, 18.8),
                (3.6, 17.6),
            ])],
            Icon::Range => &[
                Line(&[(7.4, 5.0), (4.4, 5.0), (4.4, 19.0), (7.4, 19.0)]),
                Line(&[(16.6, 5.0), (19.6, 5.0), (19.6, 19.0), (16.6, 19.0)]),
                Line(&[(8.6, 12.0), (15.4, 12.0)]),
            ],
            Icon::Info => &[Arc(12.0, 12.0, 8.6, 0.0, 360.0), Line(&[(12.0, 11.4), (12.0, 16.2)]), Dot(12.0, 8.0, 1.2)],
            Icon::Keyboard => &[
                Frame(2.8, 6.0, 18.4, 12.0, 2.6),
                Dot(7.0, 10.2, 1.0),
                Dot(10.4, 10.2, 1.0),
                Dot(13.7, 10.2, 1.0),
                Dot(17.0, 10.2, 1.0),
                Line(&[(8.4, 14.2), (15.6, 14.2)]),
            ],
            Icon::Speed => {
                &[Arc(12.0, 14.0, 8.4, 160.0, 380.0), Line(&[(12.0, 14.0), (15.6, 9.4)]), Dot(12.0, 14.0, 1.7)]
            }
            Icon::Picture => &[
                Frame(3.4, 4.4, 17.2, 15.2, 2.8),
                Dot(8.6, 9.4, 1.6),
                Line(&[(4.4, 17.0), (9.4, 13.2), (12.0, 15.4), (15.6, 11.2), (19.8, 15.4)]),
            ],
            Icon::More => &[Line(&[(9.6, 6.8), (14.8, 12.0), (9.6, 17.2)])],
            // A picture and the way it goes.
            Icon::TurnRight => &[
                Frame(4.0, 11.4, 11.0, 8.6, 2.0),
                Arc(12.4, 11.6, 6.8, -110.0, -4.0),
                Line(&[(16.0, 9.0), (19.2, 12.0), (22.0, 8.6)]),
            ],
            Icon::TurnLeft => &[
                Frame(9.0, 11.4, 11.0, 8.6, 2.0),
                Arc(11.6, 11.6, 6.8, 184.0, 290.0),
                Line(&[(8.0, 9.0), (4.8, 12.0), (2.0, 8.6)]),
            ],
            Icon::HalfTurn => &[
                Line(&[(7.6, 19.4), (7.6, 5.2)]),
                Line(&[(4.0, 8.8), (7.6, 5.2), (11.2, 8.8)]),
                Line(&[(16.4, 4.6), (16.4, 18.8)]),
                Line(&[(12.8, 15.2), (16.4, 18.8), (20.0, 15.2)]),
            ],
            Icon::MirrorSides => &[
                Line(&[(12.0, 3.8), (12.0, 20.2)]),
                Line(&[(8.4, 6.4), (8.4, 17.6), (2.8, 17.6), (8.4, 6.4)]),
                Fill(&[(16.0, 8.0), (19.8, 16.8), (16.0, 16.8)], 1.0),
            ],
            Icon::MirrorTop => &[
                Line(&[(3.8, 12.0), (20.2, 12.0)]),
                Line(&[(6.4, 8.4), (17.6, 8.4), (17.6, 2.8), (6.4, 8.4)]),
                Fill(&[(8.0, 16.0), (16.8, 19.8), (16.8, 16.0)], 1.0),
            ],
            Icon::ZoomIn => &[
                Arc(10.6, 10.6, 6.4, 0.0, 360.0),
                Line(&[(15.4, 15.4), (20.0, 20.0)]),
                Line(&[(7.8, 10.6), (13.4, 10.6)]),
                Line(&[(10.6, 7.8), (10.6, 13.4)]),
            ],
            Icon::ZoomOut => &[
                Arc(10.6, 10.6, 6.4, 0.0, 360.0),
                Line(&[(15.4, 15.4), (20.0, 20.0)]),
                Line(&[(7.8, 10.6), (13.4, 10.6)]),
            ],
            Icon::Check => &[Line(&[(5.6, 12.6), (10.2, 17.0), (18.6, 7.4)])],
        }
    }

    /// Coverage bitmap of `px` x `px` pixels.
    pub(crate) fn rasterize(self, px: u32) -> Vec<u8> {
        let px = px.max(1);
        let k = GRID / px as f32;
        let shapes = self.shapes();
        let mut out = Vec::with_capacity((px * px) as usize);
        for y in 0..px {
            for x in 0..px {
                let p = ((x as f32 + 0.5) * k, (y as f32 + 0.5) * k);
                let d = shapes.iter().map(|s| s.distance(p)).fold(f32::MAX, f32::min);
                // The edge is one device pixel wide.
                out.push(((0.5 - d / k).clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
            }
        }
        out
    }
}

fn to_segment((px, py): Point, (ax, ay): Point, (bx, by): Point) -> f32 {
    let (dx, dy) = (bx - ax, by - ay);
    let t = (((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy).max(1e-9)).clamp(0.0, 1.0);
    (px - ax - t * dx).hypot(py - ay - t * dy)
}

impl Shape {
    /// Distance from `p` to the edge of the shape, negative inside.
    fn distance(&self, p: Point) -> f32 {
        match *self {
            Line(points) => points.windows(2).map(|s| to_segment(p, s[0], s[1])).fold(f32::MAX, f32::min) - PEN / 2.0,
            Dot(x, y, r) => (p.0 - x).hypot(p.1 - y) - r,
            Arc(x, y, r, from, to) => {
                let (dx, dy) = (p.0 - x, p.1 - y);
                let turn = (dy.atan2(dx).to_degrees() - from).rem_euclid(360.0);
                let d = if turn <= to - from {
                    (dx.hypot(dy) - r).abs()
                } else {
                    // Past the ends: round caps.
                    let end = |a: f32| {
                        let (s, c) = a.to_radians().sin_cos();
                        (dx - r * c).hypot(dy - r * s)
                    };
                    end(from).min(end(to))
                };
                d - PEN / 2.0
            }
            Frame(x, y, w, h, r) => {
                let (qx, qy) = ((p.0 - x - w / 2.0).abs() - w / 2.0 + r, (p.1 - y - h / 2.0).abs() - h / 2.0 + r);
                let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
                d.abs() - PEN / 2.0
            }
            Fill(points, r) => {
                let mut d = f32::MAX;
                let mut inside = false;
                for (i, &a) in points.iter().enumerate() {
                    let b = points[(i + 1) % points.len()];
                    d = d.min(to_segment(p, a, b));
                    if (a.1 > p.1) != (b.1 > p.1) && p.0 < (b.0 - a.0) * (p.1 - a.1) / (b.1 - a.1) + a.0 {
                        inside = !inside;
                    }
                }
                (if inside { -d } else { d }) - r
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_is_drawn_and_stays_in_its_box() {
        for (i, icon) in Icon::ALL.into_iter().enumerate() {
            assert_eq!(icon as usize, i, "{icon:?} is out of order");
            assert_eq!(Icon::of_letter(icon.letter()), Some(icon));
            let n = 48usize;
            let bits = icon.rasterize(n as u32);
            assert_eq!(bits.len(), n * n);
            let ink = bits.iter().map(|&b| b as u32).sum::<u32>() / 255;
            assert!(ink > 60, "{icon:?} is nearly empty: {ink}");
            let edge = (0..n).any(|i| [i, n * (n - 1) + i, n * i, n * i + n - 1].iter().any(|&j| bits[j] > 0));
            assert!(!edge, "{icon:?} is cut off");
        }
        assert_eq!(Icon::of_letter('a'), None);
        assert_eq!(Icon::of_letter('\u{F000}'), None);
    }
}
