//! Start screen, shown when Velo runs without a video: open button, drop
//! hint, recently watched videos (with a picture and how far they were
//! watched) and the last error, if opening something failed.

use std::path::{Path, PathBuf};
use std::time::Instant;

use velo_core::Micros;
use velo_render::ui::{Icon, Painter, Rect, rgba};

use super::list::{Cover, paint_cover};
use super::messages::paint_wait;
use super::theme::*;
use super::{Hit as Control, frame};
use crate::lang::{fill, t};
use crate::library;

/// How many videos are shown at most.
pub const MAX: usize = 8;
const SIDE: f32 = 32.0;
const GAP: f32 = 18.0;
/// Height of the name and place under a picture.
const WORDS_H: f32 = 54.0;
const HEAD_H: f32 = 108.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Open,
    Recent(usize),
    Minimize,
    Maximize,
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
    /// The video a server is being asked for, and since when.
    pub opening: Option<(String, Instant)>,
}

struct Layout {
    logo: (f32, f32),
    open: Rect,
    /// Left end of the title and of the line under it, and the room there;
    /// both are centred when there are no videos to show.
    words: Rect,
    /// A picture with words under it for every video shown.
    cards: Vec<Rect>,
}

fn layout((w, h): (f32, f32), count: usize) -> Layout {
    let inner = (w - 2.0 * SIDE).min(1040.0);
    let columns = (((inner + GAP) / (210.0 + GAP)) as usize).clamp(1, 4);
    let cw = ((inner - GAP * (columns - 1) as f32) / columns as f32).min(300.0);
    let ch = cw * 9.0 / 16.0 + WORDS_H;
    let room = h - 56.0 - HEAD_H - 16.0;
    let fit = ((room + GAP) / (ch + GAP)).max(0.0) as usize;
    let rows = count.min(MAX).div_ceil(columns).min(fit).min(MAX.div_ceil(columns));
    if rows == 0 {
        let top = ((h - 210.0) / 2.0).max(40.0);
        return Layout {
            logo: (w / 2.0, top + 34.0),
            words: Rect::new(16.0, top + 82.0, w - 32.0, 48.0),
            open: Rect::new((w - 220.0) / 2.0, top + 152.0, 220.0, 46.0),
            cards: Vec::new(),
        };
    }
    let width = cw * columns as f32 + GAP * (columns - 1) as f32;
    let x = (w - width) / 2.0;
    let total = HEAD_H + rows as f32 * (ch + GAP) - GAP;
    let top = 56.0 + ((h - 56.0 - 16.0 - total) * 0.4).max(0.0);
    let button = 190.0f32.min(width * 0.45);
    Layout {
        logo: (x + 26.0, top + 24.0),
        words: Rect::new(x + 66.0, top, width - 66.0 - button - 16.0, 48.0),
        open: Rect::new(x + width - button, top + 2.0, button, 44.0),
        cards: (0..count.min(rows * columns))
            .map(|i| {
                let (row, col) = (i / columns, i % columns);
                Rect::new(x + col as f32 * (cw + GAP), top + HEAD_H + row as f32 * (ch + GAP), cw, ch)
            })
            .collect(),
    }
}

/// The app mark: a rounded tile with a play triangle and speed streaks.
pub fn paint_logo(p: &mut Painter, cx: f32, cy: f32, size: f32) {
    let r = Rect::new(cx - size / 2.0, cy - size / 2.0, size, size);
    p.rect(r, size * 0.28, rgba(0xff5a3c, 1.0));
    p.gradient(r, size * 0.28, rgba(0xc2185b, 0.85), 0.0, 1.0);
    let t = size * 0.36;
    p.triangle(Rect::new(cx - t * 0.32, cy - t / 2.0, t * 0.92, t), 1.0, white(1.0));
    for (i, len) in [0.20f32, 0.28, 0.20].iter().enumerate() {
        let y = cy - t * 0.30 + i as f32 * t * 0.30;
        let lw = size * len;
        p.rect(Rect::new(cx - t * 0.50 - lw, y - size * 0.025, lw, size * 0.05), size * 0.025, white(0.85));
    }
}

impl Welcome {
    /// The videos there is room for.
    pub fn visible(&self, size: (f32, f32)) -> &[Entry] {
        &self.recent[..layout(size, self.recent.len()).cards.len()]
    }

    pub fn hit(&self, x: f32, y: f32, size: (f32, f32), window_buttons: bool) -> Hit {
        match frame(size.0, window_buttons).hit(x, y) {
            Some(Control::Minimize) => return Hit::Minimize,
            Some(Control::Maximize) => return Hit::Maximize,
            Some(_) => return Hit::Close,
            None => {}
        }
        let l = layout(size, self.recent.len());
        if l.open.contains(x, y) {
            return Hit::Open;
        }
        l.cards.iter().position(|r| r.contains(x, y)).map_or(Hit::Background, Hit::Recent)
    }

    /// `covers` belong to the [`Welcome::visible`] videos.
    pub fn paint(&self, p: &mut Painter, size: (f32, f32), covers: &[Cover], window_buttons: bool, maximized: bool) {
        let (w, h) = size;
        let l = layout(size, self.recent.len());
        let hover = self.hover.unwrap_or(Hit::Background);

        // Quiet backdrop: near-black with a faint warm glow from the top.
        p.rect(Rect::new(0.0, 0.0, w, h), 0.0, rgba(0x111214, 1.0));
        p.gradient(Rect::new(0.0, 0.0, w, h * 0.7), 0.0, rgba(0xff5a3c, 0.08), 1.0, 0.0);
        let over = match hover {
            Hit::Close => Control::Close,
            Hit::Minimize => Control::Minimize,
            Hit::Maximize => Control::Maximize,
            _ => Control::None,
        };
        frame(w, window_buttons).paint(p, over, maximized, 0.9);

        let opening = self.opening.as_ref().map(|(name, _)| fill(t().opening, &[name]));
        let hint = opening.as_deref().or(self.error.as_deref()).unwrap_or(t().welcome_hint);
        let hint_color = if opening.is_some() {
            white(0.9)
        } else if self.error.is_some() { rgba(0xff8a7a, 1.0) } else { white(0.55) };
        let r = l.words;
        if l.cards.is_empty() {
            paint_logo(p, l.logo.0, l.logo.1, 68.0);
            centred(p, Rect::new(r.x, r.y, r.w, 26.0), "Velo", 26.0, white(0.96));
            centred(p, Rect::new(r.x, r.y + 32.0, r.w, 18.0), hint, 12.5, hint_color);
        } else {
            paint_logo(p, l.logo.0, l.logo.1, 50.0);
            p.text(r.x, r.y + 21.0, "Velo", 22.0, white(0.96));
            p.text_fit(r.x, r.y + 41.0, hint, 12.5, r.w, hint_color);
        }

        if let Some((_, since)) = &self.opening {
            paint_wait(p, l.open.center(), l.open.h / 2.0 - 4.0, since.elapsed().as_secs_f32(), 1.0);
            // Opening another one takes its place.
            return self.paint_recent(p, &l, covers, hover);
        }
        // Primary action.
        p.rect(l.open, l.open.h / 2.0, accent(if hover == Hit::Open { 1.0 } else { 0.9 }));
        let words = if self.picking { t().choosing } else { t().open_video };
        let tw = p.measure(words, 14.0).min(l.open.w - 60.0);
        let x = l.open.center().0 - (tw + 28.0) / 2.0;
        p.icon(Icon::Folder, (x + 10.0, l.open.center().1), 21.0, white(1.0));
        p.text_fit(x + 28.0, l.open.center().1 + 5.0, words, 14.0, l.open.w - 60.0, white(1.0));

        self.paint_recent(p, &l, covers, hover);
    }

    fn paint_recent(&self, p: &mut Painter, l: &Layout, covers: &[Cover], hover: Hit) {
        if let Some(first) = l.cards.first() {
            p.text(first.x, first.y - 14.0, t().recent, 13.5, white(0.7));
        }
        for (i, (r, e)) in l.cards.iter().zip(&self.recent).enumerate() {
            let cover = covers.get(i).copied().unwrap_or_default();
            let picture = Rect::new(r.x, r.y, r.w, r.h - WORDS_H);
            let hot = hover == Hit::Recent(i);
            if hot {
                p.rect(r.grow(7.0), 14.0, white(0.07));
            }
            paint_cover(p, picture, &cover, false, 1.0);
            if hot && !cover.broken {
                p.circle(picture.center().0, picture.center().1, 23.0, black(0.6));
                p.icon(Icon::Play, picture.center(), 29.0, white(1.0));
            }
            // How much of it has been watched.
            if let (Some(at), Some(d)) = (e.resume, cover.duration.filter(|&d| d > 0)) {
                let bar = Rect::new(picture.x + 2.0, picture.y + picture.h + 5.0, picture.w - 4.0, 3.0);
                p.rect(bar, 1.5, white(0.16));
                p.rect(
                    Rect::new(bar.x, bar.y, bar.w * (at as f32 / d as f32).clamp(0.0, 1.0), bar.h),
                    1.5,
                    accent(1.0),
                );
            }
            let file = library::name(&e.path);
            let name = Path::new(&file).file_stem().map(|n| n.to_string_lossy()).unwrap_or_default();
            let y = picture.y + picture.h;
            p.text_fit(r.x + 2.0, y + 25.0, &name, 13.0, r.w - 4.0, white(0.94));
            let mut x = r.x + 2.0;
            if let Some(at) = e.resume {
                x += p.text(x, y + 43.0, &fill(t().resume_from, &[&format_time(at)]), 11.5, accent(0.95)) + 10.0;
            }
            p.text_fit(x, y + 43.0, &library::place(&e.path), 11.5, r.x + r.w - x, white(0.48));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(n: usize) -> Welcome {
        let recent = (0..n).map(|i| Entry { path: format!("/{i}.mp4").into(), resume: None }).collect();
        Welcome { recent, ..Default::default() }
    }

    #[test]
    fn hits_open_and_videos() {
        let w = with(2);
        let size = (960.0, 600.0);
        let l = layout(size, 2);
        let hit = |(x, y): (f32, f32)| w.hit(x, y, size, true);
        assert_eq!(hit(l.open.center()), Hit::Open);
        assert_eq!(hit(l.cards[1].center()), Hit::Recent(1));
        assert_eq!(hit((5.0, 590.0)), Hit::Background);
        assert_eq!(hit(frame(960.0, true).close.center()), Hit::Close);
        assert_eq!(hit(frame(960.0, true).minimize.center()), Hit::Minimize);
        assert_ne!(w.hit(frame(960.0, true).minimize.center().0, 30.0, size, false), Hit::Minimize);
    }

    #[test]
    fn everything_stays_on_screen_and_apart() {
        for size in [(240.0, 135.0), (400.0, 700.0), (640.0, 360.0), (960.0, 600.0), (1600.0, 900.0), (3840.0, 2160.0)]
        {
            for n in [0, 1, 3, 8, 30] {
                let w = with(n);
                let l = layout(size, n);
                assert_eq!(w.visible(size).len(), l.cards.len());
                assert!(l.cards.len() <= n.min(MAX));
                for (i, r) in l.cards.iter().enumerate() {
                    assert!(r.x >= 0.0 && r.x + r.w <= size.0 && r.y + r.h <= size.1, "{size:?} {n}: {r:?}");
                    assert!(r.y >= l.open.y + l.open.h);
                    assert!(l.cards[..i].iter().all(|o| o.x + o.w <= r.x || o.y + o.h <= r.y || o.x >= r.x + r.w));
                }
                if !l.cards.is_empty() {
                    assert!(l.words.w > 60.0 && l.words.x + l.words.w <= l.open.x);
                }
            }
        }
        assert_eq!(layout((960.0, 600.0), 8).cards.len(), 8);
    }
}
