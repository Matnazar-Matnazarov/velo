//! Colours, common pieces and number formats, so every part of the interface
//! looks the same.

use velo_core::Micros;
use velo_render::ui::{Color, Icon, Painter, Rect, rgba};

/// Distance of everything from the edge of the window.
pub const PAD: f32 = 20.0;
/// Room a round button takes in a row.
pub const BUTTON: f32 = 40.0;

pub fn accent(a: f32) -> Color {
    rgba(0xff6b4a, a)
}

pub fn white(a: f32) -> Color {
    [1.0, 1.0, 1.0, a]
}

pub fn black(a: f32) -> Color {
    [0.0, 0.0, 0.0, a]
}

/// Dark surface of labels, and writing on light ones.
pub fn ink(a: f32) -> Color {
    rgba(0x15161a, a)
}

/// Where controls go that the window has no room for.
pub const HIDDEN: Rect = Rect::new(-9999.0, -9999.0, 0.0, 0.0);

/// Background of a panel.
pub fn card(p: &mut Painter, r: Rect, a: f32) {
    p.shadow(Rect::new(r.x, r.y + 6.0, r.w, r.h), 14.0, 22.0, black(0.5 * a));
    p.rect(r.grow(1.0), 15.0, white(0.1 * a));
    p.rect(r, 14.0, rgba(0x17181c, 0.97 * a));
}

/// Round button with an icon; `lit` while what it stands for is on.
pub fn button(p: &mut Painter, r: Rect, icon: Icon, size: f32, hot: bool, lit: bool, a: f32) {
    if r.w <= 0.0 {
        return;
    }
    if hot {
        p.circle(r.center().0, r.center().1, r.h.min(r.w) / 2.0 - 2.0, white(0.14 * a));
    }
    p.icon(icon, r.center(), size, if lit { accent(a) } else { white(0.94 * a) });
}

/// Small dark label centred on `x`, its top at `y`, kept inside the window.
/// Returns where it is.
pub fn label(p: &mut Painter, x: f32, y: f32, width: f32, text: &str, a: f32) -> Rect {
    let w = p.measure(text, 12.0) + 18.0;
    let r = Rect::new((x - w / 2.0).clamp(4.0, (width - w - 4.0).max(4.0)), y, w, 24.0);
    p.rect(r, 7.0, ink(0.94 * a));
    p.text(r.x + 9.0, r.y + 16.5, text, 12.0, white(0.96 * a));
    r
}

/// Text centred in `r`, shortened if it has to be.
pub fn centred(p: &mut Painter, r: Rect, text: &str, size: f32, color: Color) {
    let tw = p.measure(text, size).min(r.w);
    let (cx, cy) = r.center();
    p.text_fit(cx - tw / 2.0, cy + size * 0.36, text, size, r.w, color);
}

pub fn ease(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

/// "1.5×", "0.75×", "2×".
pub fn format_speed(s: f64) -> String {
    let t = format!("{s:.2}");
    let t = t.trim_end_matches('0').trim_end_matches('.');
    format!("{t}\u{00d7}")
}

pub fn format_time(t: Micros) -> String {
    let s = (t.max(0) / 1_000_000) as u64;
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert_eq!(format_speed(1.5), "1.5\u{00d7}");
        assert_eq!(format_speed(0.75), "0.75\u{00d7}");
        assert_eq!(format_speed(2.0), "2\u{00d7}");
        assert_eq!(format_time(0), "0:00");
        assert_eq!(format_time(65_500_000), "1:05");
        assert_eq!(format_time(3_725_000_000), "1:02:05");
    }
}
