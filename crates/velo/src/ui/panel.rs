//! The settings panel: tabs of rows, each a set of choices or a slider.

use velo_render::ui::{Painter, Rect};

use super::theme::*;
use super::{Hit, Osd, PANEL_BOTTOM, Setting};
use crate::lang::t;

const WIDTH: f32 = 400.0;
const INSET: f32 = 18.0;
const TAB_H: f32 = 32.0;
const OPTION_H: f32 = 30.0;
/// Height of a row's title.
const TITLE_H: f32 = 23.0;
const SLIDER_H: f32 = 22.0;
const GAP: f32 = 11.0;

pub const TABS: usize = 5;

/// The tabs by number, for whoever opens one directly.
pub mod tab {
    pub const PLAYBACK: u8 = 0;
    pub const PICTURE: u8 = 1;
    pub const SOUND: u8 = 2;
    pub const SUBTITLES: u8 = 3;
}

fn names() -> [&'static str; TABS] {
    [t().tab_playback, t().tab_picture, t().tab_sound, t().tab_subtitles, t().tab_general]
}

pub struct Row {
    pub id: Setting,
    pub title: String,
    pub kind: Kind,
}

pub enum Kind {
    Choices {
        names: Vec<String>,
        selected: Option<usize>,
    },
    /// `at` and `neutral` (where nothing is changed) are 0..1 along the way.
    Slider {
        at: f32,
        neutral: f32,
        value: String,
    },
}

impl Row {
    /// Number of choices; 0 stands for a slider.
    pub fn choices(&self) -> usize {
        match &self.kind {
            Kind::Choices { names, .. } => names.len(),
            Kind::Slider { .. } => 0,
        }
    }
}

/// Room for the name of one of `n` choices in a row.
#[cfg(test)]
pub fn option_room(n: usize) -> f32 {
    layout((1280.0, 720.0), &[n]).rows[0][0].grow(-2.0).w - 2.0
}

/// Room for the name of a tab.
#[cfg(test)]
pub fn tab_room() -> f32 {
    layout((1280.0, 720.0), &[]).tabs[0].w - 4.0
}

pub struct Layout {
    pub panel: Rect,
    pub tabs: Vec<Rect>,
    /// Rects of the choices per row, or the one of its slider.
    pub rows: Vec<Vec<Rect>>,
}

/// `rows` is the number of choices in each row, 0 for a slider; many choices
/// take several lines.
pub fn layout((w, h): (f32, f32), rows: &[usize]) -> Layout {
    let per_line = |n: usize| if n <= 5 { n.max(1) } else { 4 };
    let body = |n: usize| if n == 0 { SLIDER_H } else { n.div_ceil(per_line(n)) as f32 * OPTION_H };
    let row_h = |n: usize| TITLE_H + body(n) + GAP;
    let ph = INSET * 2.0 + TAB_H + 14.0 + rows.iter().map(|&n| row_h(n)).sum::<f32>() - GAP;
    let pw = WIDTH.min(w - 16.0);
    let panel = Rect::new((w - PAD - pw).max(8.0), (h - PANEL_BOTTOM - ph).max(8.0), pw, ph);
    let (x, inner) = (panel.x + INSET, panel.w - 2.0 * INSET);
    let tab_w = inner / TABS as f32;
    let tabs = (0..TABS).map(|i| Rect::new(x + i as f32 * tab_w, panel.y + INSET - 4.0, tab_w, TAB_H)).collect();
    let mut y = panel.y + INSET + TAB_H + 14.0;
    let rows = rows
        .iter()
        .map(|&n| {
            let top = y + TITLE_H;
            y += row_h(n);
            if n == 0 {
                return vec![Rect::new(x, top, inner, SLIDER_H)];
            }
            let seg = inner / per_line(n) as f32;
            (0..n)
                .map(|i| {
                    let (line, col) = (i / per_line(n), i % per_line(n));
                    Rect::new(x + col as f32 * seg, top + line as f32 * OPTION_H, seg, OPTION_H)
                })
                .collect()
        })
        .collect();
    Layout { panel, tabs, rows }
}

/// Place of `x` along a slider in `r`, 0..1.
fn along(r: Rect, x: f32) -> f32 {
    ((x - r.x - 7.0) / (r.w - 14.0)).clamp(0.0, 1.0)
}

impl Osd {
    fn panel_rows(&self) -> Vec<usize> {
        self.rows.iter().map(|r| r.1).collect()
    }

    pub(super) fn settings_layout(&self) -> Layout {
        layout(self.size, &self.panel_rows())
    }

    pub(super) fn hit_settings(&self, x: f32, y: f32) -> Option<Hit> {
        let l = self.settings_layout();
        if let Some(i) = l.tabs.iter().position(|r| r.contains(x, y)) {
            return Some(Hit::Tab(i as u8));
        }
        for (&(id, n), rects) in self.rows.iter().zip(&l.rows) {
            if let Some(i) = rects.iter().position(|r| r.contains(x, y)) {
                return Some(if n == 0 { Hit::Slider(id) } else { Hit::Choice(id, i as u8) });
            }
        }
        l.panel.contains(x, y).then_some(Hit::Panel)
    }

    /// Place of the pointer along the slider of `id`, 0..1.
    pub fn slider_fraction(&self, id: Setting, x: f32) -> Option<f32> {
        let i = self.rows.iter().position(|r| *r == (id, 0))?;
        Some(along(self.settings_layout().rows[i][0], x))
    }

    pub(super) fn paint_settings(&self, p: &mut Painter, rows: &[Row], a: f32) {
        let l = self.settings_layout();
        card(p, l.panel, a);
        for (i, (name, r)) in names().into_iter().zip(&l.tabs).enumerate() {
            let on = self.tab as usize == i;
            let hot = self.hover == Hit::Tab(i as u8);
            centred(
                p,
                Rect::new(r.x, r.y - 2.0, r.w, r.h),
                name,
                13.0,
                white(if on {
                    a
                } else if hot {
                    0.85 * a
                } else {
                    0.55 * a
                }),
            );
            p.rect(Rect::new(r.x, r.y + r.h - 1.0, r.w, 1.0), 0.0, white(0.1 * a));
            if on {
                p.rect(Rect::new(r.x + 6.0, r.y + r.h - 2.0, r.w - 12.0, 2.0), 1.0, accent(a));
            }
        }
        for (row, rects) in rows.iter().zip(&l.rows) {
            let (Some(first), Some(last)) = (rects.first(), rects.last()) else { continue };
            p.text(first.x, first.y - 9.0, &row.title, 12.0, white(0.6 * a));
            match &row.kind {
                Kind::Choices { names, selected } => {
                    let width = rects.iter().map(|r| r.x + r.w).fold(0.0, f32::max) - first.x;
                    p.rect(Rect::new(first.x, first.y, width, last.y + last.h - first.y), 9.0, white(0.07 * a));
                    for (i, (name, rect)) in names.iter().zip(rects).enumerate() {
                        let on = *selected == Some(i);
                        let cell = rect.grow(-2.0);
                        if on {
                            p.rect(cell, 7.0, accent(a));
                        } else if self.hover == Hit::Choice(row.id, i as u8) {
                            p.rect(cell, 7.0, white(0.1 * a));
                        }
                        let room = Rect::new(cell.x + 1.0, cell.y, cell.w - 2.0, cell.h);
                        centred(p, room, name, 12.5, white(if on { a } else { 0.84 * a }));
                    }
                }
                Kind::Slider { at, neutral, value } => {
                    let tw = p.measure(value, 12.0);
                    p.text(first.x + first.w - tw, first.y - 9.0, value, 12.0, white(0.94 * a));
                    let mid = first.y + first.h / 2.0;
                    let x = |k: f32| first.x + 7.0 + (first.w - 14.0) * k;
                    let (from, to) = (x(at.min(*neutral)), x(at.max(*neutral)));
                    p.rect(Rect::new(first.x, mid - 2.0, first.w, 4.0), 2.0, white(0.16 * a));
                    p.rect(Rect::new(x(*neutral) - 1.0, mid - 6.0, 2.0, 12.0), 1.0, white(0.35 * a));
                    p.rect(Rect::new(from, mid - 2.0, to - from, 4.0), 2.0, accent(a));
                    let hot = self.hover == Hit::Slider(row.id) || self.sliding == Some(row.id);
                    p.circle(x(*at), mid, if hot { 8.0 } else { 7.0 }, white(a));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_and_sliders_are_hit() {
        let mut o = Osd::new();
        o.size = (1280.0, 720.0);
        o.toggle_settings();
        o.rows =
            vec![(Setting::SeekShort, 5), (Setting::AudioTrack, 7), (Setting::Contrast, 0), (Setting::SeekMode, 3)];
        let l = o.settings_layout();
        for (r, (id, n)) in o.rows.clone().into_iter().enumerate() {
            for (i, choice) in l.rows[r].iter().enumerate().take(n) {
                let (x, y) = choice.center();
                assert_eq!(o.hit(x, y), Hit::Choice(id, i as u8));
            }
        }
        let slider = l.rows[2][0];
        assert_eq!(o.hit(slider.center().0, slider.center().1), Hit::Slider(Setting::Contrast));
        assert!((o.slider_fraction(Setting::Contrast, slider.center().0).unwrap() - 0.5).abs() < 1e-3);
        assert_eq!(o.slider_fraction(Setting::Contrast, 0.0), Some(0.0));
        assert_eq!(o.slider_fraction(Setting::SeekMode, 0.0), None);
        let (x, y) = l.tabs[2].center();
        assert_eq!(o.hit(x, y), Hit::Tab(2));
        assert_eq!(o.hit(l.panel.x + 5.0, l.panel.y + 5.0), Hit::Panel);
        // It fits inside the window even when that is small.
        let small = layout((320.0, 640.0), &[5, 7, 0, 3]);
        assert!(small.panel.x >= 0.0 && small.panel.x + small.panel.w <= 320.0);
    }
}
