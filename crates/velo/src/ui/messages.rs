//! What is written over the picture: subtitles, short messages, technical
//! details and the list of keys.

use velo_render::ui::{Icon, Painter, Rect};

use super::theme::*;
use crate::lang::{self, t};

pub enum Flash {
    Play,
    Pause,
    Text(String),
    /// Something with a level, 0..1 (more for sound above 100 %).
    Level(Icon, f32),
}

pub fn paint_info(p: &mut Painter, lines: &[String], controls: f32) {
    let w = lines.iter().map(|l| p.measure(l, 12.5)).fold(0.0, f32::max);
    let r = Rect::new(PAD, 14.0 + 50.0 * controls, w + 28.0, lines.len() as f32 * 19.0 + 18.0);
    p.rect(r, 10.0, black(0.68));
    for (i, l) in lines.iter().enumerate() {
        p.text(r.x + 14.0, r.y + 22.5 + i as f32 * 19.0, l, 12.5, white(0.94));
    }
}

pub fn paint_help(p: &mut Painter, w: f32, h: f32, a: f32) {
    // Two columns when there is room, and smaller type in low windows.
    let columns = if w >= 760.0 { 2 } else { 1 };
    let rows = lang::help();
    let per_column = rows.len().div_ceil(columns);
    let line = ((h - 90.0) / per_column as f32).clamp(9.0, 28.0);
    let size = (line * 0.5).clamp(6.0, 13.0);
    let (key_w, text_w) = (size * 11.0, size * 20.0);
    let (cw, ch) = ((key_w + text_w) * columns as f32 + 48.0, line * per_column as f32 + 70.0);
    let r = Rect::new((w - cw) / 2.0, ((h - ch) / 2.0).max(4.0), cw, ch);
    p.rect(Rect::new(0.0, 0.0, w, h), 0.0, black(0.45 * a));
    card(p, r, a);
    p.text(r.x + 24.0, r.y + 34.0, t().keys, 16.0, white(0.96 * a));
    for (i, (key, what)) in rows.enumerate() {
        let x = r.x + 24.0 + (i / per_column) as f32 * (key_w + text_w);
        let y = r.y + 50.0 + (i % per_column) as f32 * line;
        // The key on a cap.
        let kw = p.measure(key, size * 0.92).min(key_w - 24.0) + 14.0;
        p.rect(Rect::new(x, y + line * 0.09, kw, line * 0.82), line * 0.2, white(0.1 * a));
        p.text_fit(x + 7.0, y + line * 0.66, key, size * 0.92, key_w - 24.0, white(0.96 * a));
        p.text_fit(x + key_w, y + line * 0.66, what, size, text_w - 12.0, white(0.78 * a));
    }
}

/// Breaks `text` into lines no wider than `max_w`.
fn wrap(p: &mut Painter, text: &str, size: f32, max_w: f32) -> Vec<String> {
    let mut out = Vec::new();
    for para in text.lines() {
        let mut line = String::new();
        for word in para.split_whitespace() {
            let candidate = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
            if !line.is_empty() && p.measure(&candidate, size) > max_w {
                out.push(std::mem::replace(&mut line, word.to_string()));
            } else {
                line = candidate;
            }
        }
        if !line.is_empty() {
            out.push(line);
        }
    }
    out
}

pub fn paint_caption(p: &mut Painter, text: &str, (w, h): (f32, f32), lift: f32, scale: f32, boxed: bool) {
    let size = (h * 0.042).clamp(16.0, 46.0) * scale;
    let line_h = size * 1.32;
    let lines = wrap(p, text, size, w * 0.86);
    let mut y = h - (h * 0.055).max(18.0) - lift - line_h * lines.len() as f32;
    for line in &lines {
        let tw = p.measure(line, size);
        let (x, base) = ((w - tw) / 2.0, y + line_h * 0.76);
        if boxed {
            let pad = size * 0.32;
            p.rect(Rect::new(x - pad, y, tw + 2.0 * pad, line_h), size * 0.18, black(0.62));
        } else {
            // A black outline keeps the text readable on any picture.
            let o = (size * 0.055).max(1.0);
            let d = o * std::f32::consts::FRAC_1_SQRT_2;
            for (dx, dy) in [(-o, 0.0), (o, 0.0), (0.0, -o), (0.0, o), (-d, -d), (d, -d), (-d, d), (d, d)] {
                p.text(x + dx, base + dy, line, size, black(0.85));
            }
        }
        p.text(x, base, line, size, white(0.97));
        y += line_h;
    }
}

/// `t` runs from 0 to 1 while the message is shown.
pub fn paint_flash(p: &mut Painter, f: &Flash, t: f32, (w, h): (f32, f32)) {
    let a = if t < 0.6 { 1.0 } else { 1.0 - (t - 0.6) / 0.4 };
    let pill = |p: &mut Painter, inner: f32| {
        let r = Rect::new((w - inner) / 2.0 - 18.0, (h * 0.16).max(12.0), inner + 36.0, 40.0);
        p.rect(r, 20.0, ink(0.86 * a));
        r
    };
    match f {
        Flash::Play | Flash::Pause => {
            // Pops in slightly larger and fades out.
            let a = (1.0 - t).powf(1.5);
            p.circle(w / 2.0, h / 2.0, 36.0 * (1.0 + 0.25 * t), black(0.55 * a));
            // One size only: every size is a bitmap of its own.
            p.icon(if matches!(f, Flash::Play) { Icon::Play } else { Icon::Pause }, (w / 2.0, h / 2.0), 44.0, white(a));
        }
        Flash::Text(s) => {
            let room = (w - 52.0).max(1.0);
            let tw = p.measure(s, 15.0).min(room);
            let r = pill(p, tw);
            p.text_fit(r.x + 18.0, r.y + 25.5, s, 15.0, room, white(a));
        }
        Flash::Level(icon, level) => {
            let bar = 130.0f32.min(w - 160.0).max(20.0);
            let r = pill(p, 34.0 + bar + 52.0);
            let mid = r.center().1;
            p.icon(*icon, (r.x + 29.0, mid), 23.0, white(a));
            let part = |k: f32| Rect::new(r.x + 52.0, mid - 2.5, bar * k.clamp(0.0, 1.0), 5.0);
            p.rect(part(1.0), 2.5, white(0.22 * a));
            p.rect(part(*level), 2.5, white(a));
            p.rect(part(level - 1.0), 2.5, accent(a));
            let text = format!("{:.0}%", level * 100.0);
            let tw = p.measure(&text, 14.0);
            p.text(r.x + r.w - 18.0 - tw, mid + 5.0, &text, 14.0, white(a));
        }
    }
}
