//! The frames of the A-B range, shown over the seek bar.

use velo_core::Micros;
use velo_render::ui::{Painter, Rect};

use super::bar::TOP_H;
use super::theme::*;
use super::{Osd, View};
use crate::playlist::Repeat;

/// Number of frames shown of a range.
pub const STRIP: usize = 8;
/// Size of one, at most.
const FRAME: (f32, f32) = (96.0, 54.0);

pub struct Strip {
    pub card: Rect,
    /// All frames together; each takes an equal part.
    pub frames: Rect,
}

/// The strip sits over the seek bar around `x`, the middle of the range, and
/// left of `right`, where an open panel begins.
pub fn layout((_, h): (f32, f32), x: f32, right: f32) -> Option<Strip> {
    let one = ((right - PAD - 16.0) / STRIP as f32).min(FRAME.0);
    if one < 44.0 {
        return None;
    }
    let (w, fh) = (one * STRIP as f32, one * FRAME.1 / FRAME.0);
    let ch = fh + 36.0;
    let card = Rect::new((x - w / 2.0 - 8.0).min(right - w - 16.0).max(PAD), h - 124.0 - ch, w + 16.0, ch);
    (card.y >= TOP_H).then_some(Strip { card, frames: Rect::new(card.x + 8.0, card.y + 28.0, w, fh) })
}

/// Times of the frames shown of a range: A, B, and evenly between.
pub fn times((a, b): (Micros, Micros)) -> [Micros; STRIP] {
    std::array::from_fn(|i| a + (b - a) * i as Micros / (STRIP as Micros - 1))
}

impl Osd {
    /// Fraction 0..1 along the frames of the A-B range for pointer x.
    pub fn strip_fraction(&self, x: f32) -> Option<f32> {
        self.strip.as_ref().map(|s| ((x - s.frames.x) / s.frames.w).clamp(0.0, 1.0))
    }

    /// The frames, with a line where playback is.
    pub(super) fn paint_strip(&self, p: &mut Painter, v: &View, a: f32) {
        let (Some(s), Some((from, Some(to)))) = (&self.strip, v.loop_ab) else { return };
        card(p, s.card, a);
        let base = s.card.y + 19.0;
        let times = format!("A\u{2013}B  {} \u{2013} {}", format_time(from), format_time(to));
        let tw = p.text(s.frames.x, base, &times, 12.0, white(0.96 * a));
        // What the repeat mode makes of the range.
        let then = v.repeat.describe();
        let nw = p.measure(then, 12.0);
        if tw + nw + 20.0 <= s.frames.w {
            let c = if v.repeat == Repeat::One { accent(a) } else { white(0.55 * a) };
            p.text(s.frames.x + s.frames.w - nw, base, then, 12.0, c);
        }
        let one = s.frames.w / STRIP as f32;
        for (i, tile) in v.strip.iter().enumerate() {
            let r = Rect::new(s.frames.x + i as f32 * one + 1.0, s.frames.y, one - 2.0, s.frames.h);
            p.rect(r, 4.0, white(0.07 * a));
            if let Some(tile) = tile {
                p.turned_tile(*tile, r, 4.0, a, v.turn);
            }
        }
        if (from..=to).contains(&v.position) {
            let x = s.frames.x + s.frames.w * ((v.position - from) as f32 / (to - from).max(1) as f32);
            p.rect(Rect::new(x - 1.5, s.frames.y - 3.0, 3.0, s.frames.h + 6.0), 1.5, accent(a));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_of_a_range_stay_in_the_free_space() {
        for (w, h) in [(700.0, 500.0), (1280.0, 720.0), (3840.0, 2160.0)] {
            for x in [0.0, w / 2.0, w] {
                let s = layout((w, h), x, w - PAD).unwrap();
                assert!(s.card.x >= PAD && s.card.x + s.card.w <= w - PAD + 0.01, "{w}: {:?}", s.card);
                assert!(s.card.y + s.card.h < super::super::bar::layout((w, h), false).seek.y);
            }
        }
        assert!(layout((300.0, 500.0), 100.0, 280.0).is_none(), "too narrow");
        assert!(layout((1280.0, 200.0), 100.0, 1260.0).is_none(), "too low");
        let t = times((1_000_000, 8_000_000));
        assert_eq!((t[0], t[1], t[STRIP - 1]), (1_000_000, 2_000_000, 8_000_000));
    }
}
