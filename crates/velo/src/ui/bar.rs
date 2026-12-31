//! The title bar and the control bar: sound on the left, playback in the
//! middle, tools on the right, and the seek bar between the two times above.

use velo_core::{Chapter, Micros};
use velo_render::ui::{Icon, Painter, Rect};

use super::theme::*;
use super::{Hit, Osd, View};
use crate::lang::t;

pub const BOTTOM_H: f32 = 140.0;
pub const TOP_H: f32 = 64.0;
/// The play button is bigger than the others.
const PLAY: f32 = 52.0;
const VOLUME_W: f32 = 92.0;

#[derive(Clone, Copy)]
pub struct Layout {
    pub top: Rect,
    pub bottom: Rect,
    pub seek: Rect,
    /// The position, left of the seek bar, and the length, right of it.
    pub position: Rect,
    pub length: Rect,
    pub previous: Rect,
    pub back: Rect,
    pub play: Rect,
    pub forward: Rect,
    pub next: Rect,
    pub mute: Rect,
    pub volume: Rect,
    pub speed: Rect,
    pub range: Rect,
    pub shot: Rect,
    pub subtitles: Rect,
    pub list: Rect,
    pub gear: Rect,
    pub fullscreen: Rect,
}

/// `long`: the times need room for hours.
pub fn layout((w, h): (f32, f32), long: bool) -> Layout {
    let row_y = h - 38.0;
    let mid = w / 2.0;
    let button = |x: f32| Rect::new(x, row_y - BUTTON / 2.0, BUTTON, BUTTON);
    // Narrow windows drop what is needed least: first tools, then the outer
    // buttons of the middle group.
    let around = if w >= 500.0 { 2 } else { usize::from(w >= 340.0) };
    let half = PLAY / 2.0 + around as f32 * BUTTON;
    let beside = |k: f32, shown: bool| if shown { button(mid + k) } else { HIDDEN };
    // Room on each side of the middle group.
    let edge = PAD - 8.0;
    let room = mid - half - 12.0 - edge;
    let tools = ((room / BUTTON) as usize).max(1);
    let tool = |i: usize| if i < tools { button(w - edge - (i + 1) as f32 * BUTTON) } else { HIDDEN };
    let mute = if room >= BUTTON { button(edge) } else { HIDDEN };
    let slider = room >= BUTTON + VOLUME_W + 12.0;
    let volume = if slider { Rect::new(edge + BUTTON + 4.0, row_y - 10.0, VOLUME_W, 20.0) } else { HIDDEN };

    let time_w = if long { 62.0 } else { 46.0 };
    let bar_y = h - 86.0;
    let bar_x = PAD + time_w + 7.0;
    Layout {
        top: Rect::new(0.0, 0.0, w, TOP_H),
        bottom: Rect::new(0.0, h - BOTTOM_H, w, BOTTOM_H),
        seek: Rect::new(bar_x, bar_y - 10.0, (w - 2.0 * bar_x).max(1.0), 20.0),
        position: Rect::new(PAD, bar_y - 10.0, time_w, 20.0),
        length: Rect::new(w - PAD - time_w, bar_y - 10.0, time_w, 20.0),
        previous: beside(-half, around == 2),
        back: beside(-PLAY / 2.0 - BUTTON, around >= 1),
        play: Rect::new(mid - PLAY / 2.0, row_y - PLAY / 2.0, PLAY, PLAY),
        forward: beside(PLAY / 2.0, around >= 1),
        next: beside(half - BUTTON, around == 2),
        mute,
        volume,
        fullscreen: tool(0),
        gear: tool(1),
        list: tool(2),
        subtitles: tool(3),
        shot: tool(4),
        range: tool(5),
        speed: tool(6),
    }
}

/// The buttons a window has when nobody else draws them.
#[derive(Clone, Copy)]
pub struct Frame {
    pub minimize: Rect,
    pub maximize: Rect,
    pub close: Rect,
}

/// `all`: more than the close button makes sense here.
pub fn frame(w: f32, all: bool) -> Frame {
    let at = |i: f32| Rect::new(w - 10.0 - (i + 1.0) * 38.0, 11.0, 38.0, 38.0);
    let some = all && w >= 340.0;
    Frame {
        close: at(0.0),
        maximize: if some { at(1.0) } else { HIDDEN },
        minimize: if some { at(2.0) } else { HIDDEN },
    }
}

impl Frame {
    pub fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        [(self.close, Hit::Close), (self.maximize, Hit::Maximize), (self.minimize, Hit::Minimize)]
            .into_iter()
            .find(|(r, _)| r.contains(x, y))
            .map(|(_, h)| h)
    }

    pub fn paint(&self, p: &mut Painter, hover: Hit, maximized: bool, a: f32) {
        button(p, self.close, Icon::Close, 20.0, hover == Hit::Close, false, a);
        let icon = if maximized { Icon::Windowed } else { Icon::Maximize };
        button(p, self.maximize, icon, 18.0, hover == Hit::Maximize, false, a);
        button(p, self.minimize, Icon::Minimize, 20.0, hover == Hit::Minimize, false, a);
    }

    /// Left edge of the buttons.
    pub fn left(&self) -> f32 {
        [self.close, self.maximize, self.minimize].iter().filter(|r| r.w > 0.0).map(|r| r.x).fold(f32::MAX, f32::min)
    }
}

/// Time between the pictures shown over the seek bar.
pub fn peek_step(duration: Micros) -> Micros {
    (duration / 160).max(200_000)
}

/// Place of the picture over the time label at `label_y`; none in windows too
/// small for it.
pub fn peek_rect((w, _): (f32, f32), x: f32, label_y: f32, shape: f32) -> Option<Rect> {
    const LONG: f32 = 213.0;
    let (pw, ph) = if shape >= 1.0 { (LONG, LONG / shape) } else { (LONG * shape, LONG) };
    let y = label_y - 9.0 - ph;
    (w >= pw + 24.0 && y >= 64.0).then(|| Rect::new((x - pw / 2.0).clamp(8.0, w - pw - 8.0), y, pw, ph))
}

/// The chapter playing at `t`.
pub fn chapter_at(chapters: &[Chapter], t: Micros) -> Option<&Chapter> {
    chapters[..chapters.partition_point(|c| c.start <= t)].last()
}

impl Osd {
    pub(super) fn paint_title(&self, p: &mut Painter, v: &View, a: f32) {
        let f = frame(v.size.0, self.window_buttons);
        let room = f.left() - PAD - 12.0;
        p.text_fit(PAD, 29.0, v.title, 15.5, room, white(0.96 * a));
        // In the smallest windows the seek bar needs this place.
        if v.size.1 >= BOTTOM_H + 50.0 {
            p.text_fit(PAD, 48.0, v.subtitle, 12.0, room, white(0.58 * a));
        }
        f.paint(p, self.hover, v.maximized, a);
    }

    pub(super) fn paint_seek(&self, p: &mut Painter, l: &Layout, v: &View, a: f32) {
        let s = l.seek;
        let length = v.duration.filter(|&d| d > 0);
        let along = |t: Micros| length.map_or(s.x, |d| s.x + s.w * (t as f32 / d as f32).clamp(0.0, 1.0));
        let hot = self.hover == Hit::Seek || self.scrubbing;
        let track_h = if hot { 6.0 } else { 4.0 };
        let mid = s.y + s.h / 2.0;
        let ty = mid - track_h / 2.0;
        let part = |x0: f32, x1: f32| Rect::new(x0, ty, x1 - x0, track_h);
        p.rect(part(s.x, s.x + s.w), track_h / 2.0, white(0.26 * a));
        if hot && let Some((x, _)) = self.pointer {
            p.rect(part(s.x, x.clamp(s.x, s.x + s.w)), track_h / 2.0, white(0.22 * a));
        }
        let now = along(v.position);
        p.rect(part(s.x, now), track_h / 2.0, accent(a));
        // Gaps where chapters begin.
        for c in v.chapters.iter().filter(|c| c.start > 0 && length.is_some_and(|d| c.start < d)) {
            p.rect(Rect::new(along(c.start) - 1.0, ty, 2.0, track_h), 0.0, black(0.8 * a));
        }
        if let [Some(x0), Some(x1)] = self.marks {
            p.rect(Rect::new(x0, ty - 3.0, (x1 - x0).max(2.0), track_h + 6.0), 3.0, white(0.35 * a));
        }
        p.circle(now, mid, if hot { 7.5 } else { 5.0 }, white(a));
        for (end, x, name) in [(false, self.marks[0], "A"), (true, self.marks[1], "B")] {
            let Some(x) = x else { continue };
            // A flag to take hold of, on a pole through the bar.
            let hot = self.hover == Hit::Mark(end) || self.marking == Some(end);
            let k = if hot { 9.0 } else { 7.5 };
            p.rect(Rect::new(x - 1.0, ty - 8.0, 2.0, track_h + 13.0), 1.0, white(a));
            p.rect(Rect::new(x - k, ty - 7.0 - 2.0 * k, 2.0 * k, 2.0 * k), 5.0, white(a));
            let tw = p.measure(name, 11.0);
            p.text(x - tw / 2.0, ty - 3.0 - k, name, 11.0, ink(a));
        }

        let base = mid + 4.5;
        p.text(l.position.x, base, &format_time(v.position), 12.5, white(0.96 * a));
        let right = match length {
            Some(d) if v.remaining => format!("\u{2212}{}", format_time(d - v.position)),
            Some(d) => format_time(d),
            None if v.live => t().live.into(),
            None => "\u{2013}:\u{2013}\u{2013}".into(),
        };
        let tw = p.measure(&right, 12.5);
        if v.live {
            p.circle(l.length.x + l.length.w - tw - 9.0, mid, 3.0, accent(a));
        }
        let light = if self.hover == Hit::Length { 0.96 } else { 0.62 };
        p.text(l.length.x + l.length.w - tw, base, &right, 12.5, white(light * a));
    }

    pub(super) fn paint_buttons(&self, p: &mut Painter, l: &Layout, v: &View, a: f32) {
        let hot = |h: Hit| self.hover == h;
        // Playback.
        button(p, l.previous, Icon::Previous, 24.0, hot(Hit::Previous), false, a);
        button(p, l.next, Icon::Next, 24.0, hot(Hit::Next), false, a);
        for (r, icon, h) in [(l.back, Icon::Back, Hit::Back), (l.forward, Icon::Forward, Hit::Forward)] {
            if r.w > 0.0 {
                button(p, r, icon, 27.0, hot(h), false, a);
                let secs = v.skip.to_string();
                let tw = p.measure(&secs, 8.5);
                p.text(r.center().0 - tw / 2.0, r.center().1 + 4.4, &secs, 8.5, white(0.94 * a));
            }
        }
        let (cx, cy) = l.play.center();
        p.circle(cx, cy, if hot(Hit::Play) { 24.0 } else { 22.5 }, white(if hot(Hit::Play) { a } else { 0.94 * a }));
        p.icon(if v.paused { Icon::Play } else { Icon::Pause }, (cx, cy), 27.0, ink(a));

        // Sound.
        let speaker = match v.volume {
            _ if v.muted => Icon::Muted,
            x if x <= 0.0 => Icon::VolumeNone,
            x if x <= 0.5 => Icon::VolumeLow,
            _ => Icon::VolumeHigh,
        };
        button(p, l.mute, speaker, 23.0, hot(Hit::Mute), false, a);
        let vol = l.volume;
        let bar = |k: f32| Rect::new(vol.x, vol.y + vol.h / 2.0 - 2.0, vol.w * k, 4.0);
        let level = if v.muted { 0.0 } else { v.volume };
        p.rect(bar(1.0), 2.0, white(0.26 * a));
        p.rect(bar(level.min(1.0)), 2.0, white(0.94 * a));
        // The part above 100 %, reached with the keys and the wheel.
        p.rect(bar((level - 1.0).clamp(0.0, 1.0)), 2.0, accent(a));
        if vol.w > 0.0 && (hot(Hit::Volume) || self.adjusting_volume) {
            p.circle(vol.x + vol.w * level.min(1.0), vol.y + vol.h / 2.0, 6.0, white(a));
        }

        // Tools.
        for (r, icon, size, h, lit) in [
            (l.fullscreen, if v.fullscreen { Icon::Windowed } else { Icon::Fullscreen }, 22.0, Hit::Fullscreen, false),
            (l.gear, Icon::Settings, 23.0, Hit::Gear, self.settings_open),
            (l.list, Icon::List, 23.0, Hit::List, self.list_open),
            (l.subtitles, Icon::Subtitles, 23.0, Hit::Subtitles, v.subtitles_on),
            (l.shot, Icon::Camera, 23.0, Hit::Shot, false),
        ] {
            button(p, r, icon, size, hot(h), lit, a);
        }
        if l.range.w > 0.0 {
            range_button(p, l.range, v.loop_ab, hot(Hit::Range), a);
        }
        if l.speed.w > 0.0 {
            if hot(Hit::Speed) {
                p.rect(l.speed.grow(-3.0), 17.0, white(0.14 * a));
            }
            let changed = (v.speed - 1.0).abs() > 1e-3;
            centred(p, l.speed, &format_speed(v.speed), 13.0, if changed { accent(a) } else { white(0.94 * a) });
        }
    }

    /// Name and key of the button under the pointer.
    pub(super) fn tooltip(&self, l: &Layout, v: &View) -> Option<(Rect, String)> {
        let (r, text) = match self.hover {
            Hit::Previous => (l.previous, t().previous_video),
            Hit::Next => (l.next, t().next_video),
            Hit::Back => (l.back, t().back),
            Hit::Forward => (l.forward, t().forward),
            Hit::Play => (l.play, if v.paused { t().play } else { t().pause }),
            Hit::Mute => (l.mute, if v.muted { t().unmute } else { t().mute }),
            Hit::Range => {
                let next = match v.loop_ab {
                    None => t().range_a,
                    Some((_, None)) => t().range_b,
                    Some(_) => t().range_clear,
                };
                (l.range, next)
            }
            Hit::Speed => (l.speed, t().speed_button),
            Hit::Subtitles => (l.subtitles, t().subtitles_button),
            Hit::List => (l.list, t().list_button),
            Hit::Shot => (l.shot, t().shot_button),
            Hit::Gear => (l.gear, t().settings_button),
            Hit::Length => (l.length, if v.remaining { t().show_length } else { t().show_remaining }),
            Hit::Fullscreen => (l.fullscreen, if v.fullscreen { t().windowed } else { t().fullscreen }),
            _ => return None,
        };
        Some((r, text.to_string()))
    }

    /// The time under the pointer on the seek bar, with a picture of it.
    pub(super) fn paint_peek(&self, p: &mut Painter, l: &Layout, v: &View, a: f32) {
        if self.hover != Hit::Seek && !self.scrubbing {
            return;
        }
        let (Some((x, _)), Some(d)) = (self.pointer, v.duration) else { return };
        let s = l.seek;
        let x = x.clamp(s.x, s.x + s.w);
        let at = (d as f64 * ((x - s.x) / s.w) as f64) as Micros;
        let mut text = format_time(at);
        if let Some(c) = chapter_at(v.chapters, at).filter(|c| !c.title.is_empty()) {
            text = format!("{text}  \u{00b7}  {}", c.title);
        }
        let b = label(p, x, s.y - 28.0, v.size.0, &text, a);
        if let Some((tile, shape)) = v.peek
            && let Some(r) = peek_rect(v.size, x, b.y, if v.turn.sideways() { 1.0 / shape } else { shape })
        {
            p.shadow(r.grow(2.0), 9.0, 14.0, black(0.5 * a));
            p.rect(r.grow(2.0), 9.0, white(0.9 * a));
            p.whole_tile(tile, r, 7.0, a, v.turn);
        }
    }
}

/// "A–B", each letter lit once its point is set.
fn range_button(p: &mut Painter, r: Rect, range: Option<(Micros, Option<Micros>)>, hot: bool, a: f32) {
    let (cx, cy) = r.center();
    if hot {
        p.circle(cx, cy, 18.0, white(0.14 * a));
    }
    let color = |set: bool| if set { accent(a) } else { white(0.94 * a) };
    let (from, to) = (range.is_some(), range.is_some_and(|r| r.1.is_some()));
    let tw = p.measure("A", 13.5);
    p.text(cx - 5.0 - tw, cy + 5.0, "A", 13.5, color(from));
    p.rect(Rect::new(cx - 3.0, cy - 1.0, 6.0, 2.0), 1.0, color(to));
    p.text(cx + 5.0, cy + 5.0, "B", 13.5, color(to));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_never_overlap() {
        for w in (240..=1000).chain([1280, 3840]) {
            for long in [false, true] {
                let l = layout((w as f32, 400.0), long);
                let below = [
                    l.previous,
                    l.back,
                    l.play,
                    l.forward,
                    l.next,
                    l.mute,
                    l.volume,
                    l.speed,
                    l.range,
                    l.shot,
                    l.subtitles,
                    l.list,
                    l.gear,
                    l.fullscreen,
                ];
                for row in [&below[..], &[l.position, l.seek, l.length]] {
                    let mut row: Vec<Rect> = row.iter().copied().filter(|r| r.w > 0.0).collect();
                    row.sort_by(|a, b| a.x.total_cmp(&b.x));
                    for pair in row.windows(2) {
                        assert!(pair[0].x + pair[0].w <= pair[1].x + 0.01, "width {w}: {pair:?}");
                    }
                    assert!(row[0].x >= 0.0 && row.last().unwrap().x + row.last().unwrap().w <= w as f32);
                }
                assert!(l.fullscreen.w > 0.0 && l.seek.w > 60.0, "width {w}");
            }
        }
        // A usual window has room for everything.
        let l = layout((860.0, 480.0), true);
        assert!([l.speed, l.range, l.previous, l.volume].iter().all(|r| r.w > 0.0));
    }

    #[test]
    fn times_fit_beside_the_seek_bar() {
        let mut p = Painter::new();
        for (long, text) in [(false, "\u{2212}59:59"), (true, "\u{2212}9:59:59")] {
            let l = layout((900.0, 500.0), long);
            assert!(p.measure(text, 12.5) <= l.length.w + 6.0, "{text}");
        }
    }

    #[test]
    fn pictures_over_the_seek_bar_stay_on_screen() {
        for (size, shape) in [((1280.0, 720.0), 16.0 / 9.0), ((700.0, 500.0), 9.0 / 16.0), ((3000.0, 900.0), 1.0)] {
            for x in [0.0, size.0 / 2.0, size.0] {
                let r = peek_rect(size, x, size.1 - 100.0, shape).unwrap();
                assert!(r.x >= 0.0 && r.x + r.w <= size.0 && r.y >= 64.0 && r.y + r.h < size.1 - 100.0, "{r:?}");
                assert!((r.w / r.h - shape).abs() < 1e-3);
            }
        }
        assert!(peek_rect((200.0, 720.0), 50.0, 600.0, 1.78).is_none());
        assert!(peek_rect((1280.0, 200.0), 50.0, 100.0, 1.78).is_none());
        // Few enough pictures for all of them to be kept a while.
        assert_eq!((peek_step(5_000_000), peek_step(7_200_000_000)), (200_000, 45_000_000));
    }

    #[test]
    fn finds_the_current_chapter() {
        let c = |start| Chapter { start, title: String::new() };
        let list = [c(10), c(20)];
        assert_eq!(chapter_at(&list, 5), None);
        assert_eq!(chapter_at(&list, 10).map(|c| c.start), Some(10));
        assert_eq!(chapter_at(&list, 99).map(|c| c.start), Some(20));
    }
}
