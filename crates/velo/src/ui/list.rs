//! The playlist panel: a picture, name, length and size for every video, and
//! what happens after the last one.

use velo_core::Micros;
use velo_render::ui::{Icon, Painter, Rect};

use super::bar::TOP_H;
use super::theme::*;
use super::{Hit, Osd, PANEL_BOTTOM, View};
use crate::lang::t;
use crate::playlist::Repeat;

const WIDTH: f32 = 400.0;
const INSET: f32 = 16.0;
const HEAD: f32 = 54.0;
const ITEM_H: f32 = 68.0;
/// Covers have the shape of a picture tile, 16:9.
const COVER: (f32, f32) = (96.0, 54.0);
/// Longest side of the picture playing next to the playlist.
const PREVIEW: f32 = 320.0;

/// What is known about a video.
#[derive(Clone, Copy, Debug, Default)]
pub struct Cover {
    /// Tile of the picture atlas with its cover, once there is one.
    pub tile: Option<usize>,
    /// It cannot be opened.
    pub broken: bool,
    pub duration: Option<Micros>,
    pub size: Option<(u32, u32)>,
}

pub struct Layout {
    pub panel: Rect,
    repeat: Rect,
    shuffle: Rect,
    /// First item's rect; the others follow every `ITEM_H`.
    first: Rect,
    /// How many items fit.
    pub fit: usize,
}

pub fn layout((w, h): (f32, f32), count: usize) -> Layout {
    let pw = WIDTH.min(w - 16.0);
    let room = (h - PANEL_BOTTOM - TOP_H - HEAD - 8.0).max(ITEM_H);
    let fit = ((room / ITEM_H) as usize).max(1);
    let ph = HEAD + fit.min(count.max(1)) as f32 * ITEM_H + 8.0;
    let panel = Rect::new((w - PAD - pw).max(8.0), (h - PANEL_BOTTOM - ph).max(8.0), pw, ph);
    let head = |i: f32| Rect::new(panel.x + panel.w - 10.0 - i * 38.0, panel.y + 8.0, 38.0, 38.0);
    Layout {
        panel,
        shuffle: head(1.0),
        repeat: head(2.0),
        first: Rect::new(panel.x + 8.0, panel.y + HEAD, panel.w - 16.0, ITEM_H),
        fit,
    }
}

/// Where the picture of a preview goes: left of the playlist, level with its
/// item. `None` when there is no room; the item then shows it alone.
fn preview_rect((_, h): (f32, f32), panel: Rect, item: Rect, (pw, ph): (u32, u32)) -> Option<Rect> {
    let room = (panel.x - 14.0 - PAD, h - PANEL_BOTTOM - TOP_H);
    let (pw, ph) = (pw.max(1) as f32, ph.max(1) as f32);
    let k = (PREVIEW / pw.max(ph)).min(room.0 / pw).min(room.1 / ph);
    let (w, ph) = (pw * k, ph * k);
    if k <= 0.0 || w.max(ph) < 160.0 {
        return None;
    }
    let y = (item.center().1 - ph / 2.0).clamp(TOP_H, (h - PANEL_BOTTOM - ph).max(TOP_H));
    Some(Rect::new(panel.x - 14.0 - w, y, w, ph))
}

pub fn repeat_icon(r: Repeat) -> Icon {
    match r {
        Repeat::Next => Icon::InOrder,
        Repeat::All => Icon::Repeat,
        Repeat::One => Icon::RepeatOne,
        Repeat::Stop => Icon::StopAtEnd,
    }
}

impl Osd {
    fn list_layout(&self) -> Layout {
        layout(self.size, self.items)
    }

    /// Opens or closes the playlist, with item `at` in view.
    pub fn toggle_list(&mut self, at: Option<usize>, count: usize) {
        let open = !self.list_open;
        self.close_panels();
        self.list_open = open;
        self.items = count;
        self.scroll = at.unwrap_or(0).saturating_sub(self.list_layout().fit / 2);
        self.scroll_list(0);
    }

    /// The list follows a finger that has moved down by `by`.
    pub fn drag_list(&mut self, by: f32) {
        self.dragged -= by;
        let items = (self.dragged / ITEM_H).trunc();
        self.dragged -= items * ITEM_H;
        self.scroll_list(items as isize);
    }

    pub fn scroll_list(&mut self, by: isize) {
        let last = self.items.saturating_sub(self.list_layout().fit);
        self.scroll = self.scroll.saturating_add_signed(by).min(last);
    }

    /// The items of the open playlist that are on screen.
    pub fn visible_items(&self) -> std::ops::Range<usize> {
        if !self.list_open {
            return 0..0;
        }
        self.scroll..(self.scroll + self.list_layout().fit).min(self.items)
    }

    /// Whether the pointer is over the open playlist (the wheel scrolls it).
    pub fn over_list(&self) -> bool {
        self.list_open && self.pointer.is_some_and(|(x, y)| self.list_layout().panel.contains(x, y))
    }

    pub(super) fn hit_list(&self, x: f32, y: f32) -> Option<Hit> {
        let l = self.list_layout();
        if l.shuffle.contains(x, y) {
            return Some(Hit::Shuffle);
        }
        if l.repeat.contains(x, y) {
            return Some(Hit::Repeat);
        }
        if x >= l.first.x && x < l.first.x + l.first.w && y >= l.first.y {
            let row = ((y - l.first.y) / ITEM_H) as usize;
            if row < l.fit && self.scroll + row < self.items {
                return Some(Hit::Item(self.scroll + row));
            }
        }
        l.panel.contains(x, y).then_some(Hit::Panel)
    }

    pub(super) fn paint_list(&mut self, p: &mut Painter, v: &View, a: f32) {
        let l = layout(self.size, v.list.len());
        card(p, l.panel, a);
        let (x, base) = (l.panel.x + INSET, l.panel.y + 33.0);
        let tw = p.text(x, base, t().list, 15.0, white(0.96 * a));
        let count = match v.list_at {
            Some(i) => format!("{} / {}", i + 1, v.list.len()),
            None => v.list.len().to_string(),
        };
        p.text(x + tw + 10.0, base, &count, 12.5, white(0.5 * a));
        // Going on in order is what everyone expects: not lit.
        let lit = v.repeat != Repeat::Next;
        button(p, l.repeat, repeat_icon(v.repeat), 21.0, self.hover == Hit::Repeat, lit, a);
        button(p, l.shuffle, Icon::Shuffle, 21.0, self.hover == Hit::Shuffle, v.shuffle, a);

        for (row, i) in self.visible_items().enumerate() {
            let r = Rect::new(l.first.x, l.first.y + row as f32 * ITEM_H, l.first.w, ITEM_H);
            let current = v.list_at == Some(i);
            if self.hover == Hit::Item(i) {
                p.rect(r.grow(-1.0), 10.0, white(0.1 * a));
            } else if current {
                p.rect(r.grow(-1.0), 10.0, white(0.06 * a));
            }
            let cover = v.covers.get(row).copied().unwrap_or_default();
            let c = Rect::new(r.x + 7.0, r.y + (ITEM_H - COVER.1) / 2.0, COVER.0, COVER.1);
            let playing = v.preview.is_some_and(|(k, _)| k == i);
            paint_cover(p, c, &cover, playing, a);
            if current && !playing {
                let (cx, cy) = c.center();
                p.circle(cx, cy, 15.0, black(0.6 * a));
                p.icon(Icon::Play, (cx, cy), 19.0, accent(a));
            }

            let x = c.x + c.w + 12.0;
            let room = r.x + r.w - 12.0 - x;
            let color = if current { accent(a) } else { white(0.92 * a) };
            let (first, rest) = two_lines(p, &v.list[i], 13.0, room);
            let mut y = r.y + if rest.is_empty() { 30.0 } else { 21.0 };
            p.text_fit(x, y, first, 13.0, room, color);
            if !rest.is_empty() {
                y += 17.0;
                p.text_fit(x, y, rest, 13.0, room, color);
            }
            let about = match cover.size {
                _ if cover.broken => t().unplayable.to_string(),
                Some((w, h)) => format!("{w}\u{00d7}{h}"),
                None => String::new(),
            };
            p.text_fit(x, y + 17.0, &about, 11.5, room, white(0.5 * a));
        }
        if let Some((i, size)) = v.preview
            && let Some(row) = i.checked_sub(self.scroll).filter(|&row| row < l.fit)
        {
            let item = Rect::new(l.first.x, l.first.y + row as f32 * ITEM_H, l.first.w, ITEM_H);
            if let Some(r) = preview_rect(self.size, l.panel, item, size) {
                card(p, r.grow(4.0), a);
                p.preview(r, 10.0, a);
            }
        }
        if v.list.len() > l.fit {
            let track = Rect::new(l.panel.x + l.panel.w - 6.0, l.first.y, 3.0, l.fit as f32 * ITEM_H);
            let k = track.h / v.list.len() as f32;
            let bar = Rect::new(track.x, track.y + self.scroll as f32 * k, 3.0, (l.fit as f32 * k).max(12.0));
            p.rect(bar, 1.5, white(0.3 * a));
        }
    }
}

/// Cover of a video: a still, or its preview while that plays.
pub fn paint_cover(p: &mut Painter, r: Rect, c: &Cover, playing: bool, a: f32) {
    p.rect(r, 8.0, white(0.07 * a));
    match c.tile {
        _ if playing => p.preview(r, 8.0, a),
        Some(tile) => p.tile(tile, r, 8.0, a),
        None => p.icon(if c.broken { Icon::Close } else { Icon::Play }, r.center(), 22.0, white(0.25 * a)),
    }
    if let Some(d) = c.duration {
        let text = format_time(d);
        let tw = p.measure(&text, 10.5);
        let b = Rect::new(r.x + r.w - tw - 12.0, r.y + r.h - 19.0, tw + 8.0, 15.0);
        p.rect(b, 4.0, black(0.72 * a));
        p.text(b.x + 4.0, b.y + 11.2, &text, 10.5, white(0.96 * a));
    }
}

/// Splits a file name that is too long for one line of width `room`, after a
/// space or other separator when there is one late enough in the line.
fn two_lines<'a>(p: &mut Painter, s: &'a str, size: f32, room: f32) -> (&'a str, &'a str) {
    if p.measure(s, size) <= room {
        return (s, "");
    }
    let ends: Vec<usize> = s.char_indices().map(|(i, _)| i).skip(1).collect();
    let fits = ends.partition_point(|&e| p.measure(&s[..e], size) <= room);
    let Some(&cut) = fits.checked_sub(1).and_then(|i| ends.get(i)) else { return (s, "") };
    let nice = s[..cut].char_indices().rev().find(|(_, c)| " -_.".contains(*c)).map(|(i, c)| i + c.len_utf8());
    let cut = nice.filter(|&n| n * 2 > cut).unwrap_or(cut);
    (s[..cut].trim_end(), s[cut..].trim_start())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playlist_scrolls_and_its_items_are_hit() {
        let mut o = Osd::new();
        o.size = (1280.0, 720.0);
        o.toggle_list(Some(90), 100);
        let l = layout(o.size, 100);
        let (x, y) = l.first.center();
        let Hit::Item(top) = o.hit(x, y) else { panic!("an item") };
        assert!(top <= 90 && 90 < top + l.fit, "the current video is in view");
        o.scroll_list(1000);
        assert_eq!(o.hit(x, y), Hit::Item(100 - l.fit));
        // The item under a resting pointer changes with it.
        o.pointer = Some((x, y));
        o.arrange((1280.0, 720.0), false, 100, &[]);
        assert_eq!(o.hover, Hit::Item(100 - l.fit));
        o.scroll_list(-1);
        o.arrange((1280.0, 720.0), false, 100, &[]);
        assert_eq!(o.hover, Hit::Item(99 - l.fit));
        o.scroll_list(-1000);
        assert_eq!(o.hit(x, y + ITEM_H), Hit::Item(1));
        assert_eq!(o.hit(l.repeat.center().0, l.repeat.center().1), Hit::Repeat);
        assert_eq!(o.hit(l.shuffle.center().0, l.shuffle.center().1), Hit::Shuffle);
        // Short lists: nothing below the last item, and only one panel at a time.
        o.items = 2;
        assert_ne!(o.hit(x, layout(o.size, 2).first.y + 2.5 * ITEM_H), Hit::Item(2));
        o.toggle_settings();
        assert!(!o.list_open && o.close_panels() && !o.close_panels());
    }

    #[test]
    fn previews_keep_their_shape_and_stay_on_screen() {
        let size = (1280.0, 720.0);
        let l = layout(size, 50);
        for row in [0, l.fit - 1] {
            let item = Rect::new(l.first.x, l.first.y + row as f32 * ITEM_H, l.first.w, ITEM_H);
            for (w, h) in [(512, 288), (288, 512)] {
                let r = preview_rect(size, l.panel, item, (w, h)).unwrap();
                assert!((r.w / r.h - w as f32 / h as f32).abs() < 0.01);
                assert!(r.x >= PAD && r.x + r.w < l.panel.x && r.y >= TOP_H && r.y + r.h <= 720.0 - PANEL_BOTTOM);
            }
        }
        let small = layout((420.0, 600.0), 50);
        assert!(preview_rect((420.0, 600.0), small.panel, small.first, (512, 288)).is_none());
    }

    #[test]
    fn long_names_take_two_lines() {
        let mut p = Painter::new();
        assert_eq!(two_lines(&mut p, "a.mp4", 13.0, 200.0), ("a.mp4", ""));
        let (first, rest) = two_lines(&mut p, "69cd94cf-cb10-419b-8741-1c5980a4c0de.mp4", 13.0, 200.0);
        assert!(first.ends_with('-') && !rest.is_empty() && p.measure(first, 13.0) <= 200.0, "{first} | {rest}");
        let (first, rest) = two_lines(&mut p, "Ўзбекфильм\u{2014}маҳаллададувдувгап", 13.0, 100.0);
        assert!(!first.is_empty() && !rest.is_empty());
        assert_eq!(two_lines(&mut p, "abc", 13.0, 1.0).0, "abc");
    }
}
