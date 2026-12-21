//! Start screen, shown when Velo runs without a video: open button, drop
//! hint, recently watched videos (with where they were left off) and the
//! last error, if opening something failed.

use std::path::PathBuf;

use velo_core::Micros;
use velo_render::ui::{Color, Painter, Rect, rgba};

use crate::osd::format_time;

const CARD_W: f32 = 440.0;
const ROW_H: f32 = 46.0;
const MAX_ROWS: usize = 6;

fn accent(a: f32) -> Color {
    rgba(0xff6b4a, a)
}
fn white(a: f32) -> Color {
    [1.0, 1.0, 1.0, a]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    None,
    Open,
    Recent(usize),
    Close,
    Background,
}

pub struct Entry {
    pub path: PathBuf,
    pub resume: Option<Micros>,
}

#[derive(Default)]
pub struct Welcome {
    pub recent: Vec<Entry>,
    pub error: Option<String>,
    pub hover: Option<Hit>,
    /// True while the file chooser is open (button shows it is busy).
    pub picking: bool,
}

struct Layout {
    logo: (f32, f32),
    open: Rect,
    rows: Vec<Rect>,
    close: Rect,
    recent_label_y: f32,
    hint_y: f32,
}

fn layout(size: (f32, f32), rows: usize) -> Layout {
    let (w, h) = size;
    let card_w = CARD_W.min(w - 32.0);
    let rows = rows.min(MAX_ROWS);
    let list_h = if rows > 0 { 34.0 + rows as f32 * ROW_H } else { 0.0 };
    let total = 92.0 + 28.0 + 52.0 + 36.0 + list_h;
    let top = ((h - total) / 2.0).max(56.0);
    let x = (w - card_w) / 2.0;
    let logo = (w / 2.0, top + 34.0);
    let open = Rect::new((w - 220.0) / 2.0, top + 120.0, 220.0, 48.0);
    let hint_y = open.y + open.h + 28.0;
    let recent_label_y = hint_y + 44.0;
    let rows = (0..rows).map(|i| Rect::new(x, recent_label_y + 12.0 + i as f32 * ROW_H, card_w, ROW_H - 4.0)).collect();
    Layout { logo, open, rows, close: Rect::new(w - 52.0, 12.0, 40.0, 40.0), recent_label_y, hint_y }
}

/// The app mark: a rounded tile with a play triangle and speed streaks.
pub fn paint_logo(p: &mut Painter, cx: f32, cy: f32, size: f32) {
    let r = Rect::new(cx - size / 2.0, cy - size / 2.0, size, size);
    p.rect(r, size * 0.28, rgba(0xff5a3c, 1.0));
    p.gradient(r, rgba(0xc2185b, 0.85), 0.0, 1.0);
    let t = size * 0.36;
    p.triangle(Rect::new(cx - t * 0.32, cy - t / 2.0, t * 0.92, t), 1.0, white(1.0));
    for (i, len) in [0.20f32, 0.28, 0.20].iter().enumerate() {
        let y = cy - t * 0.30 + i as f32 * t * 0.30;
        let lw = size * len;
        p.rect(Rect::new(cx - t * 0.50 - lw, y - size * 0.025, lw, size * 0.05), size * 0.025, white(0.85));
    }
}

impl Welcome {
    pub fn hit(&self, x: f32, y: f32, size: (f32, f32)) -> Hit {
        let l = layout(size, self.recent.len());
        if l.close.contains(x, y) {
            return Hit::Close;
        }
        if l.open.contains(x, y) {
            return Hit::Open;
        }
        for (i, r) in l.rows.iter().enumerate() {
            if r.contains(x, y) {
                return Hit::Recent(i);
            }
        }
        Hit::Background
    }

    pub fn paint(&self, p: &mut Painter, size: (f32, f32)) {
        let (w, _h) = size;
        let l = layout(size, self.recent.len());
        let hover = self.hover.unwrap_or(Hit::None);

        // Quiet backdrop: near-black with a faint warm glow from the top.
        let full = Rect::new(0.0, 0.0, w, _h);
        p.rect(full, 0.0, rgba(0x111214, 1.0));
        p.gradient(Rect::new(0.0, 0.0, w, _h * 0.7), rgba(0xff5a3c, 0.10), 1.0, 0.0);

        // Close button (the window has no decorations).
        let (cx, cy) = l.close.center();
        if hover == Hit::Close {
            p.circle(cx, cy, 17.0, white(0.12));
        }
        let tw = p.measure("×", 22.0);
        p.text(cx - tw / 2.0, cy + 7.5, "×", 22.0, white(0.8));

        paint_logo(p, l.logo.0, l.logo.1, 68.0);
        let title = "Velo";
        let tw = p.measure(title, 26.0);
        p.text((w - tw) / 2.0, l.logo.1 + 66.0, title, 26.0, white(0.96));

        // Primary action.
        let o = l.open;
        let a = if hover == Hit::Open { 1.0 } else { 0.88 };
        p.rect(o, o.h / 2.0, accent(a));
        let label = if self.picking { "Tanlanmoqda…" } else { "Videoni ochish" };
        let lw = p.measure(label, 15.0);
        p.text(o.x + (o.w - lw) / 2.0, o.y + 30.0, label, 15.0, white(1.0));

        let hint = match &self.error {
            Some(e) => e.as_str(),
            None => "yoki faylni shu yerga tashlang  ·  Ctrl+O  ·  Ctrl+N yangi oyna",
        };
        let color = if self.error.is_some() { rgba(0xff8a7a, 1.0) } else { white(0.5) };
        let hw = p.measure(hint, 12.5).min(w - 32.0);
        p.text_fit((w - hw) / 2.0, l.hint_y, hint, 12.5, w - 32.0, color);

        if l.rows.is_empty() {
            return;
        }
        let x = l.rows[0].x;
        p.text(x + 4.0, l.recent_label_y, "So\u{2018}nggi videolar", 12.5, white(0.5));
        for (i, (r, e)) in l.rows.iter().zip(&self.recent).enumerate() {
            if hover == Hit::Recent(i) {
                p.rect(*r, 10.0, white(0.08));
            }
            // Small play glyph.
            p.circle(r.x + 22.0, r.y + r.h / 2.0, 14.0, white(0.07));
            p.triangle(Rect::new(r.x + 18.5, r.y + r.h / 2.0 - 5.5, 9.0, 11.0), 1.0, white(0.75));
            let name = e.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let folder = e
                .path
                .parent()
                .and_then(|d| d.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let right = match e.resume {
                Some(t) => format!("{}  dan", format_time(t)),
                None => String::new(),
            };
            let rw = if right.is_empty() { 0.0 } else { p.measure(&right, 12.0) + 12.0 };
            let text_x = r.x + 46.0;
            let max_w = r.w - 46.0 - rw - 8.0;
            p.text_fit(text_x, r.y + 18.0, &name, 13.5, max_w, white(0.92));
            p.text_fit(text_x, r.y + 35.0, &folder, 11.5, max_w, white(0.45));
            if !right.is_empty() {
                p.text(r.x + r.w - rw, r.y + 27.0, &right, 12.0, accent(0.95));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hits_open_and_rows() {
        let w = Welcome {
            recent: vec![Entry { path: "/a.mp4".into(), resume: None }, Entry { path: "/b.mp4".into(), resume: Some(5) }],
            ..Default::default()
        };
        let size = (960.0, 600.0);
        let l = layout(size, 2);
        let (ox, oy) = l.open.center();
        assert_eq!(w.hit(ox, oy, size), Hit::Open);
        let (rx, ry) = l.rows[1].center();
        assert_eq!(w.hit(rx, ry, size), Hit::Recent(1));
        assert_eq!(w.hit(5.0, 590.0, size), Hit::Background);
        let (cx, cy) = l.close.center();
        assert_eq!(w.hit(cx, cy, size), Hit::Close);
    }
}
