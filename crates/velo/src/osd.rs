//! On-screen controls: layout, hit testing, animation and painting.
//!
//! Everything is in logical pixels. The controls fade in when the pointer
//! moves and fade out after a short idle time while playing; when hidden
//! nothing is drawn, so playback costs no more than without a UI.

use std::time::{Duration, Instant};

use velo_core::{Chapter, Micros};
use velo_render::ui::{Color, Painter, Rect, rgba};

use crate::playlist::Repeat;

const IDLE: Duration = Duration::from_millis(2500);
const FADE: f32 = 0.16; // seconds for a full fade
const FLASH: Duration = Duration::from_millis(700);

const BOTTOM_H: f32 = 132.0;
const TOP_H: f32 = 64.0;
const PAD: f32 = 20.0;
const BTN: f32 = 40.0;

fn accent(a: f32) -> Color {
    rgba(0xff6b4a, a)
}
fn white(a: f32) -> Color {
    [1.0, 1.0, 1.0, a]
}
fn black(a: f32) -> Color {
    [0.0, 0.0, 0.0, a]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    None,
    Video,
    TopBar,
    Seek,
    Play,
    Back,
    Forward,
    Mute,
    Volume,
    Fullscreen,
    Close,
    Gear,
    Previous,
    Next,
    Repeat,
    List,
    /// Saves the picture on screen as an image.
    Shot,
    /// A video in the playlist panel.
    Item(usize),
    Shuffle,
    /// A tab of the settings panel.
    Tab(u8),
    /// A choice in the settings panel: (row, option).
    Choice(Setting, u8),
    /// Elsewhere inside an open panel.
    Panel,
}

/// What a row of the settings panel changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setting {
    SeekShort,
    SeekLong,
    SeekMode,
    Repeat,
    Speed,
    Aspect,
    Rotation,
    Brightness,
    Contrast,
    Saturation,
    VolumeStep,
    AudioTrack,
    SubTrack,
    SubSize,
    SubBox,
    SubDelay,
}

pub const TABS: [&str; 4] = ["Ijro", "Rasm", "Ovoz", "Subtitr"];

/// A row of the settings panel.
pub struct Row {
    pub id: Setting,
    pub title: String,
    pub options: Vec<String>,
    pub selected: Option<usize>,
}

impl Hit {
    /// Parts of the controls; the pointer resting on them keeps them shown.
    fn is_control(self) -> bool {
        !matches!(self, Hit::None | Hit::Video)
    }
}

pub enum Flash {
    Play,
    Pause,
    Text(String),
}

/// What the controls show; filled in by the player each frame.
pub struct View<'a> {
    pub size: (f32, f32),
    pub position: Micros,
    pub duration: Option<Micros>,
    pub paused: bool,
    pub volume: f32,
    pub muted: bool,
    pub fullscreen: bool,
    pub title: &'a str,
    pub subtitle: &'a str,
    /// Rows of the open settings tab.
    pub rows: Vec<Row>,
    pub repeat: Repeat,
    pub shuffle: bool,
    /// File names of the playlist, and which one is playing.
    pub list: &'a [String],
    pub list_at: Option<usize>,
    pub chapters: &'a [Chapter],
    /// Loop points: start, and end once it is set.
    pub loop_ab: Option<(Micros, Option<Micros>)>,
    /// Technical details to show, one per line; empty when switched off.
    pub info: Vec<String>,
    /// Subtitle size, 1.0 = normal.
    pub caption_scale: f32,
    /// Draw a dark box behind subtitles (otherwise they are outlined).
    pub caption_box: bool,
    /// Subtitle text to show now.
    pub caption: Option<&'a str>,
    /// Playback speed (1.0 = normal).
    pub speed: f64,
}

#[derive(Clone, Copy)]
struct Layout {
    top: Rect,
    bottom: Rect,
    seek: Rect,
    previous: Rect,
    back: Rect,
    play: Rect,
    forward: Rect,
    next: Rect,
    mute: Rect,
    volume: Rect,
    time_x: f32,
    row_y: f32,
    repeat: Rect,
    list: Rect,
    shot: Rect,
    gear: Rect,
    fullscreen: Rect,
    close: Rect,
}

/// Where controls go that the window has no room for.
const HIDDEN: Rect = Rect::new(-9999.0, -9999.0, 0.0, 0.0);

fn layout((w, h): (f32, f32)) -> Layout {
    let row_y = h - 34.0;
    let btn = |x: f32| Rect::new(x, row_y - BTN / 2.0, BTN, BTN);
    // Narrow windows drop the least needed controls first.
    let (wide, roomy, medium, small) = (w >= 760.0, w >= 600.0, w >= 540.0, w >= 380.0);
    let mut x = PAD - 8.0;
    let mut left = |shown: bool| {
        if !shown {
            return HIDDEN;
        }
        x += BTN;
        btn(x - BTN)
    };
    let previous = left(wide);
    let back = left(medium);
    let play = left(true);
    let forward = left(medium);
    let next = left(wide);
    let mut x = x + 8.0;
    let mute = if small { btn(x) } else { HIDDEN };
    if small {
        x += BTN;
    }
    let volume = if wide { Rect::new(x, row_y - 10.0, 84.0, 20.0) } else { HIDDEN };
    let time_x = if wide { x + 84.0 + 18.0 } else { x + 6.0 };
    let mut x = w - PAD + 8.0;
    let mut right = |shown: bool| {
        if !shown {
            return HIDDEN;
        }
        x -= BTN;
        btn(x)
    };
    Layout {
        top: Rect::new(0.0, 0.0, w, TOP_H),
        bottom: Rect::new(0.0, h - BOTTOM_H, w, BOTTOM_H),
        seek: Rect::new(PAD, h - 76.0, (w - 2.0 * PAD).max(1.0), 20.0),
        previous,
        back,
        play,
        forward,
        next,
        mute,
        volume,
        time_x,
        row_y,
        fullscreen: right(true),
        gear: right(small),
        shot: right(roomy),
        list: right(medium),
        repeat: right(small),
        close: Rect::new(w - 12.0 - BTN, 12.0, BTN, BTN),
    }
}

const PANEL_W: f32 = 340.0;
/// Room left under panels, so the time shown over the seek bar stays clear.
const PANEL_BOTTOM: f32 = 114.0;
const PANEL_PAD: f32 = 16.0;
const TAB_H: f32 = 30.0;
const OPTION_H: f32 = 30.0;
const ITEM_H: f32 = 34.0;

struct PanelLayout {
    panel: Rect,
    tabs: Vec<Rect>,
    /// Option rects per row.
    rows: Vec<Vec<Rect>>,
}

/// `options` is the number of options in each row; long rows wrap.
fn panel_layout((w, h): (f32, f32), options: &[usize]) -> PanelLayout {
    let per_line = |n: usize| if n <= 5 { n.max(1) } else { 4 };
    let row_h = |n: usize| 22.0 + n.max(1).div_ceil(per_line(n)) as f32 * OPTION_H + 8.0;
    let ph = PANEL_PAD * 2.0 + TAB_H + 14.0 + options.iter().map(|&n| row_h(n)).sum::<f32>();
    let pw = PANEL_W.min(w - 16.0);
    let panel = Rect::new((w - PAD - pw).max(8.0), (h - PANEL_BOTTOM - ph).max(8.0), pw, ph);
    let (x, inner) = (panel.x + PANEL_PAD, panel.w - 2.0 * PANEL_PAD);
    let tab_w = inner / TABS.len() as f32;
    let tabs = (0..TABS.len()).map(|i| Rect::new(x + i as f32 * tab_w, panel.y + PANEL_PAD, tab_w, TAB_H)).collect();
    let mut y = panel.y + PANEL_PAD + TAB_H + 14.0;
    let rows = options
        .iter()
        .map(|&n| {
            let seg = inner / per_line(n) as f32;
            let top = y + 22.0;
            y += row_h(n);
            (0..n)
                .map(|i| {
                    let (line, col) = (i / per_line(n), i % per_line(n));
                    Rect::new(x + col as f32 * seg, top + line as f32 * OPTION_H, seg, OPTION_H)
                })
                .collect()
        })
        .collect();
    PanelLayout { panel, tabs, rows }
}

struct ListLayout {
    panel: Rect,
    shuffle: Rect,
    /// First item's rect; the others follow every `ITEM_H`.
    first: Rect,
    /// How many items fit.
    fit: usize,
}

fn list_layout((w, h): (f32, f32), count: usize) -> ListLayout {
    let pw = PANEL_W.min(w - 16.0);
    let head = PANEL_PAD + 34.0;
    let room = (h - PANEL_BOTTOM - TOP_H - head - 10.0).max(ITEM_H);
    let fit = ((room / ITEM_H) as usize).max(1);
    let ph = head + fit.min(count.max(1)) as f32 * ITEM_H + 10.0;
    let panel = Rect::new((w - PAD - pw).max(8.0), (h - PANEL_BOTTOM - ph).max(8.0), pw, ph);
    ListLayout {
        panel,
        shuffle: Rect::new(panel.x + panel.w - PANEL_PAD - 88.0, panel.y + 12.0, 88.0, 26.0),
        first: Rect::new(panel.x + 8.0, panel.y + head, panel.w - 16.0, ITEM_H),
        fit,
    }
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

pub struct Osd {
    shown: f32,
    last_tick: Instant,
    active_until: Instant,
    pub pointer: Option<(f32, f32)>,
    pub hover: Hit,
    pub scrubbing: bool,
    pub adjusting_volume: bool,
    flash: Option<(Flash, Instant)>,
    size: (f32, f32),
    pub settings_open: bool,
    pub tab: u8,
    pub list_open: bool,
    /// First item shown in the playlist panel.
    scroll: usize,
    pub help_open: bool,
    /// Shape of the panels when last painted, for hit testing.
    rows: Vec<(Setting, usize)>,
    items: usize,
}

impl Osd {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            shown: 1.0,
            last_tick: now,
            active_until: now + IDLE,
            pointer: None,
            hover: Hit::None,
            scrubbing: false,
            adjusting_volume: false,
            flash: None,
            size: (1.0, 1.0),
            settings_open: false,
            tab: 0,
            list_open: false,
            scroll: 0,
            help_open: false,
            rows: Vec::new(),
            items: 0,
        }
    }

    /// Shows the controls for a while (pointer moved, key pressed...).
    pub fn poke(&mut self) {
        self.active_until = Instant::now() + IDLE;
    }

    pub fn flash(&mut self, f: Flash) {
        self.flash = Some((f, Instant::now()));
    }

    fn panel_open(&self) -> bool {
        self.settings_open || self.list_open || self.help_open
    }

    /// Closes whatever panel is open; `false` if none was.
    pub fn close_panels(&mut self) -> bool {
        let open = self.panel_open();
        (self.settings_open, self.list_open, self.help_open) = (false, false, false);
        open
    }

    pub fn toggle_settings(&mut self) {
        let open = !self.settings_open;
        self.close_panels();
        self.settings_open = open;
    }

    /// Opens or closes the playlist, with item `at` in view.
    pub fn toggle_list(&mut self, at: Option<usize>, count: usize) {
        let open = !self.list_open;
        self.close_panels();
        self.list_open = open;
        self.items = count;
        let fit = list_layout(self.size, count).fit;
        self.scroll = at.unwrap_or(0).saturating_sub(fit / 2);
        self.scroll_list(0);
    }

    pub fn toggle_help(&mut self) {
        let open = !self.help_open;
        self.close_panels();
        self.help_open = open;
    }

    pub fn scroll_list(&mut self, by: isize) {
        let last = self.items.saturating_sub(list_layout(self.size, self.items).fit);
        self.scroll = self.scroll.saturating_add_signed(by).min(last);
    }

    /// Whether the pointer is over the open playlist (the wheel scrolls it).
    pub fn over_list(&self) -> bool {
        self.list_open && self.pointer.is_some_and(|(x, y)| list_layout(self.size, self.items).panel.contains(x, y))
    }

    pub fn hit(&self, x: f32, y: f32) -> Hit {
        let l = layout(self.size);
        let shown = self.shown > 0.05;
        if shown && self.settings_open {
            let counts: Vec<usize> = self.rows.iter().map(|r| r.1).collect();
            let pl = panel_layout(self.size, &counts);
            if let Some(i) = pl.tabs.iter().position(|r| r.contains(x, y)) {
                return Hit::Tab(i as u8);
            }
            for ((id, _), row) in self.rows.iter().zip(&pl.rows) {
                if let Some(i) = row.iter().position(|r| r.contains(x, y)) {
                    return Hit::Choice(*id, i as u8);
                }
            }
            if pl.panel.contains(x, y) {
                return Hit::Panel;
            }
        }
        if shown && self.list_open {
            let l = list_layout(self.size, self.items);
            if l.shuffle.contains(x, y) {
                return Hit::Shuffle;
            }
            if x >= l.first.x && x < l.first.x + l.first.w && y >= l.first.y {
                let row = ((y - l.first.y) / ITEM_H) as usize;
                if row < l.fit && self.scroll + row < self.items {
                    return Hit::Item(self.scroll + row);
                }
            }
            if l.panel.contains(x, y) {
                return Hit::Panel;
            }
        }
        if shown {
            for (r, h) in [
                (l.close, Hit::Close),
                (l.previous, Hit::Previous),
                (l.back, Hit::Back),
                (l.play, Hit::Play),
                (l.forward, Hit::Forward),
                (l.next, Hit::Next),
                (l.repeat, Hit::Repeat),
                (l.list, Hit::List),
                (l.shot, Hit::Shot),
                (l.mute, Hit::Mute),
                (l.volume.grow(4.0), Hit::Volume),
                (l.fullscreen, Hit::Fullscreen),
                (l.gear, Hit::Gear),
                (l.seek.grow(2.0), Hit::Seek),
            ] {
                if r.contains(x, y) {
                    return h;
                }
            }
            if l.top.contains(x, y) {
                return Hit::TopBar;
            }
        }
        if x >= 0.0 && y >= 0.0 && x < self.size.0 && y < self.size.1 { Hit::Video } else { Hit::None }
    }

    /// Fraction 0..1 along the seek bar for pointer x.
    pub fn seek_fraction(&self, x: f32) -> f32 {
        let s = layout(self.size).seek;
        ((x - s.x) / s.w).clamp(0.0, 1.0)
    }

    pub fn volume_fraction(&self, x: f32) -> f32 {
        let v = layout(self.size).volume;
        ((x - v.x) / v.w).clamp(0.0, 1.0)
    }

    fn wanted(&self, paused: bool, now: Instant) -> f32 {
        let keep = paused || self.panel_open() || self.scrubbing || self.adjusting_volume || self.hover.is_control() || now < self.active_until;
        if keep { 1.0 } else { 0.0 }
    }

    /// True while the pointer should be hidden (controls gone, playing).
    pub fn hide_pointer(&self) -> bool {
        self.shown == 0.0 && self.pointer.is_some()
    }

    /// Advances animations. Returns whether a redraw is needed now and when
    /// the controls next need attention on their own.
    pub fn tick(&mut self, paused: bool, now: Instant) -> (bool, Option<Instant>) {
        let dt = (now - self.last_tick).as_secs_f32();
        self.last_tick = now;
        let target = self.wanted(paused, now);
        let before = self.shown;
        if self.shown < target {
            self.shown = (self.shown + dt / FADE).min(target);
        } else if self.shown > target {
            self.shown = (self.shown - dt / FADE).max(target);
        }
        let mut redraw = self.shown != before;
        let mut next: Option<Instant> = None;
        let frame = now + Duration::from_millis(16);
        if self.shown != target {
            next = Some(frame);
        } else if target == 1.0 && !paused && !self.panel_open() && !self.scrubbing && !self.hover.is_control() {
            next = Some(self.active_until.max(now));
        }
        if let Some((_, at)) = &self.flash {
            if now - *at >= FLASH {
                self.flash = None;
                redraw = true;
            } else {
                redraw = true;
                next = Some(next.map_or(frame, |n| n.min(frame)));
            }
        }
        (redraw, next)
    }

    pub fn paint(&mut self, p: &mut Painter, v: &View) {
        self.size = v.size;
        let (w, h) = v.size;
        let l = layout(v.size);
        let a = ease(self.shown);

        if let Some(text) = v.caption {
            // Sit above the controls while they are shown.
            let lift = (BOTTOM_H - 20.0) * a;
            paint_caption(p, text, w, h, lift, v.caption_scale, v.caption_box);
        }
        if let Some((f, at)) = &self.flash {
            let t = at.elapsed().as_secs_f32() / FLASH.as_secs_f32();
            paint_flash(p, f, t.min(1.0), w, h);
        }
        self.rows = v.rows.iter().map(|r| (r.id, r.options.len())).collect();
        self.items = v.list.len();
        if !v.info.is_empty() {
            paint_info(p, &v.info, a);
        }
        if a <= 0.0 {
            return;
        }

        // Scrims keep white controls readable on bright video.
        p.gradient(l.bottom, black(0.75 * a), 0.0, 1.0);
        p.gradient(Rect::new(0.0, 0.0, w, TOP_H + 24.0), black(0.6 * a), 1.0, 0.0);

        // Title.
        let close_hover = self.hover == Hit::Close;
        let title_w = w - 2.0 * PAD - BTN - 8.0;
        p.text_fit(PAD, 30.0, v.title, 15.0, title_w, white(0.96 * a));
        p.text_fit(PAD, 49.0, v.subtitle, 12.0, title_w, white(0.55 * a));
        if close_hover {
            p.circle(l.close.center().0, l.close.center().1, 17.0, white(0.14 * a));
        }
        let (cx, cy) = l.close.center();
        let tw = p.measure("×", 22.0);
        p.text(cx - tw / 2.0, cy + 7.5, "×", 22.0, white(0.9 * a));

        // Seek bar.
        let s = l.seek;
        let frac = match v.duration {
            Some(d) if d > 0 => (v.position as f32 / d as f32).clamp(0.0, 1.0),
            _ => 0.0,
        };
        let hot = self.hover == Hit::Seek || self.scrubbing;
        let track_h = if hot { 6.0 } else { 4.0 };
        let ty = s.y + s.h / 2.0 - track_h / 2.0;
        p.rect(Rect::new(s.x, ty, s.w, track_h), track_h / 2.0, white(0.24 * a));
        let hover_x = self.pointer.map(|(x, _)| x.clamp(s.x, s.x + s.w));
        if hot && let Some(hx) = hover_x {
            p.rect(Rect::new(s.x, ty, hx - s.x, track_h), track_h / 2.0, white(0.22 * a));
        }
        p.rect(Rect::new(s.x, ty, s.w * frac, track_h), track_h / 2.0, accent(a));
        if let Some(d) = v.duration.filter(|&d| d > 0) {
            let at = |t: Micros| s.x + s.w * (t as f32 / d as f32).clamp(0.0, 1.0);
            // Gaps where chapters begin.
            for c in v.chapters.iter().filter(|c| c.start > 0 && c.start < d) {
                p.rect(Rect::new(at(c.start) - 1.0, ty, 2.0, track_h), 0.0, black(0.8 * a));
            }
            if let Some((from, to)) = v.loop_ab {
                let (x0, x1) = (at(from), to.map(at));
                if let Some(x1) = x1 {
                    p.rect(Rect::new(x0, ty - 3.0, (x1 - x0).max(2.0), track_h + 6.0), 3.0, white(0.35 * a));
                }
                for (x, name) in [(Some(x0), "A"), (x1, "B")] {
                    let Some(x) = x else { continue };
                    p.rect(Rect::new(x - 1.0, ty - 6.0, 2.0, track_h + 12.0), 1.0, white(a));
                    let tw = p.measure(name, 11.0);
                    p.text(x - tw / 2.0, ty - 9.0, name, 11.0, white(a));
                }
            }
        }
        let knob = if hot { 7.0 } else { 0.0 };
        if knob > 0.0 {
            p.circle(s.x + s.w * frac, s.y + s.h / 2.0, knob, white(a));
        }

        // Button row.
        let btn_bg = |p: &mut Painter, r: Rect, hit: Hit, me: &Osd| {
            if me.hover == hit {
                let (cx, cy) = r.center();
                p.circle(cx, cy, 18.0, white(0.14 * a));
            }
        };
        btn_bg(p, l.previous, Hit::Previous, self);
        btn_bg(p, l.next, Hit::Next, self);
        btn_bg(p, l.repeat, Hit::Repeat, self);
        btn_bg(p, l.list, Hit::List, self);
        btn_bg(p, l.shot, Hit::Shot, self);
        btn_bg(p, l.back, Hit::Back, self);
        btn_bg(p, l.play, Hit::Play, self);
        btn_bg(p, l.forward, Hit::Forward, self);
        btn_bg(p, l.mute, Hit::Mute, self);
        btn_bg(p, l.fullscreen, Hit::Fullscreen, self);
        btn_bg(p, l.gear, Hit::Gear, self);
        for (open, r) in [(self.settings_open, l.gear), (self.list_open, l.list)] {
            if open {
                let (cx, cy) = r.center();
                p.circle(cx, cy, 18.0, white(0.2 * a));
            }
        }

        let fg = white(0.95 * a);
        track_icon(p, l.previous, -1.0, fg);
        track_icon(p, l.next, 1.0, fg);
        skip_icon(p, l.back, -1.0, fg);
        let (px, py) = l.play.center();
        if v.paused {
            p.triangle(Rect::new(px - 6.0, py - 9.0, 16.0, 18.0), 1.0, fg);
        } else {
            p.rect(Rect::new(px - 7.0, py - 8.5, 5.0, 17.0), 1.5, fg);
            p.rect(Rect::new(px + 2.0, py - 8.5, 5.0, 17.0), 1.5, fg);
        }
        skip_icon(p, l.forward, 1.0, fg);
        speaker_icon(p, l.mute, v.muted, v.volume, fg);

        let vol = l.volume;
        let vh = 4.0;
        let vy = vol.y + vol.h / 2.0 - vh / 2.0;
        let vf = if v.muted { 0.0 } else { v.volume.clamp(0.0, 1.0) };
        p.rect(Rect::new(vol.x, vy, vol.w, vh), 2.0, white(0.24 * a));
        p.rect(Rect::new(vol.x, vy, vol.w * vf, vh), 2.0, white(0.95 * a));
        if self.hover == Hit::Volume || self.adjusting_volume {
            p.circle(vol.x + vol.w * vf, vol.y + vol.h / 2.0, 6.0, white(a));
        }

        let pos = format_time(v.position);
        let dur = v.duration.map(format_time).unwrap_or_else(|| "–:––".into());
        let base = l.row_y + 5.0;
        let x = l.time_x;
        let pw = p.text(x, base, &pos, 13.0, white(0.96 * a));
        // The very narrowest windows have room for one of the two only.
        let dw = if w < 380.0 { 0.0 } else { p.text(x + pw, base, &format!("  /  {dur}"), 13.0, white(0.55 * a)) };
        if (v.speed - 1.0).abs() > 1e-3 {
            // Accent pill so a changed speed is never missed.
            let label = format_speed(v.speed);
            let tw = p.measure(&label, 12.0);
            let r = Rect::new(x + pw + dw + 10.0, base - 12.0, tw + 12.0, 17.0);
            p.rect(r, 8.5, accent(0.9 * a));
            p.text(r.x + 6.0, base, &label, 12.0, white(a));
        }

        fullscreen_icon(p, l.fullscreen, v.fullscreen, fg);
        gear_icon(p, l.gear, fg);
        list_icon(p, l.list, fg);
        camera_icon(p, l.shot, fg);
        repeat_icon(p, l.repeat, v.repeat, a);

        if !self.panel_open()
            && let Some((r, text)) = self.tooltip(&l, v)
        {
            let tw = p.measure(&text, 12.0) + 16.0;
            let x = (r.center().0 - tw / 2.0).clamp(4.0, (w - tw - 4.0).max(4.0));
            // Above the seek bar, so it never covers it.
            let b = Rect::new(x, l.seek.y - 26.0, tw, 22.0);
            p.rect(b, 6.0, rgba(0x15161a, 0.92 * a));
            p.text(b.x + 8.0, b.y + 15.5, &text, 12.0, white(a));
        }

        if self.settings_open {
            self.paint_panel(p, &v.rows, a);
        }
        if self.list_open {
            self.paint_list(p, v, a);
        }
        if self.help_open {
            paint_help(p, w, h, a);
        }
        // Last, so nothing covers the time under the pointer.
        if hot && let (Some(hx), Some(d)) = (hover_x, v.duration) {
            let t = (d as f64 * ((hx - s.x) / s.w) as f64) as Micros;
            let mut label = format_time(t);
            if let Some(c) = chapter_at(v.chapters, t).filter(|c| !c.title.is_empty()) {
                label = format!("{label}  \u{00b7}  {}", c.title);
            }
            let lw = p.measure(&label, 12.0) + 16.0;
            let bx = (hx - lw / 2.0).clamp(4.0, w - lw - 4.0);
            let b = Rect::new(bx, s.y - 30.0, lw, 22.0);
            p.rect(b, 6.0, rgba(0x15161a, 0.92 * a));
            p.text(b.x + 8.0, b.y + 15.5, &label, 12.0, white(a));
        }
    }

    /// Name and key of the button under the pointer.
    fn tooltip(&self, l: &Layout, v: &View) -> Option<(Rect, String)> {
        let on = |b: bool, yes: &str, no: &str| if b { yes.to_string() } else { no.to_string() };
        Some(match self.hover {
            Hit::Previous => (l.previous, "Oldingi video (P)".into()),
            Hit::Next => (l.next, "Keyingi video (N)".into()),
            Hit::Back => (l.back, "Orqaga (\u{2190})".into()),
            Hit::Forward => (l.forward, "Oldinga (\u{2192})".into()),
            Hit::Play => (l.play, on(v.paused, "Ijro (Space)", "Pauza (Space)")),
            Hit::Mute => (l.mute, on(v.muted, "Ovozni yoqish (M)", "Ovozni o\u{2018}chirish (M)")),
            Hit::Repeat => (l.repeat, format!("{} (R)", v.repeat.describe())),
            Hit::List => (l.list, "Ro\u{2018}yxat (Tab)".into()),
            Hit::Shot => (l.shot, "Kadrni rasmga olish (C)".into()),
            Hit::Gear => (l.gear, "Sozlamalar (S)".into()),
            Hit::Fullscreen => (l.fullscreen, on(v.fullscreen, "Oynaga qaytish (F)", "To\u{2018}liq ekran (F)")),
            _ => return None,
        })
    }

    fn paint_panel(&self, p: &mut Painter, rows: &[Row], a: f32) {
        let counts: Vec<usize> = rows.iter().map(|r| r.options.len()).collect();
        let pl = panel_layout(self.size, &counts);
        card(p, pl.panel, a);
        for (i, (name, r)) in TABS.iter().zip(&pl.tabs).enumerate() {
            let on = self.tab as usize == i;
            let hot = self.hover == Hit::Tab(i as u8);
            let tw = p.measure(name, 13.5);
            let (cx, cy) = r.center();
            p.text(cx - tw / 2.0, cy + 4.0, name, 13.5, white(if on { a } else if hot { 0.8 * a } else { 0.5 * a }));
            let line = if on { accent(a) } else { white(0.08 * a) };
            p.rect(Rect::new(r.x, r.y + r.h - 2.0, r.w, 2.0), 0.0, line);
        }
        for (row, rects) in rows.iter().zip(&pl.rows) {
            let (Some(first), Some(last)) = (rects.first(), rects.last()) else { continue };
            p.text(first.x, first.y - 8.0, &row.title, 12.0, white(0.55 * a));
            let width = rects.iter().map(|r| r.x + r.w).fold(0.0, f32::max) - first.x;
            p.rect(Rect::new(first.x, first.y, width, last.y + last.h - first.y), 9.0, white(0.07 * a));
            for (i, (label, rect)) in row.options.iter().zip(rects).enumerate() {
                let on = row.selected == Some(i);
                let hot = self.hover == Hit::Choice(row.id, i as u8);
                let cell = rect.grow(-2.0);
                if on {
                    p.rect(cell, 7.0, accent(a));
                } else if hot {
                    p.rect(cell, 7.0, white(0.1 * a));
                }
                let room = cell.w - 2.0;
                let tw = p.measure(label, 12.5).min(room);
                let (cx, cy) = cell.center();
                p.text_fit(cx - tw / 2.0, cy + 4.5, label, 12.5, room, white(if on { a } else { 0.82 * a }));
            }
        }
    }

    fn paint_list(&mut self, p: &mut Painter, v: &View, a: f32) {
        self.scroll_list(0);
        let l = list_layout(self.size, v.list.len());
        card(p, l.panel, a);
        let head = match v.list_at {
            Some(i) => format!("Ro\u{2018}yxat  {} / {}", i + 1, v.list.len()),
            None => "Ro\u{2018}yxat".into(),
        };
        p.text(l.panel.x + PANEL_PAD, l.panel.y + 30.0, &head, 14.0, white(0.96 * a));
        let hot = self.hover == Hit::Shuffle;
        p.rect(l.shuffle, 13.0, if v.shuffle { accent(a) } else { white(if hot { 0.16 } else { 0.08 } * a) });
        let tw = p.measure("Aralash", 12.5);
        let (cx, cy) = l.shuffle.center();
        p.text(cx - tw / 2.0, cy + 4.5, "Aralash", 12.5, white(if v.shuffle { a } else { 0.82 * a }));
        for (row, (i, name)) in v.list.iter().enumerate().skip(self.scroll).take(l.fit).enumerate() {
            let r = Rect::new(l.first.x, l.first.y + row as f32 * ITEM_H, l.first.w, ITEM_H);
            let current = v.list_at == Some(i);
            if self.hover == Hit::Item(i) {
                p.rect(r.grow(-1.0), 8.0, white(0.1 * a));
            } else if current {
                p.rect(r.grow(-1.0), 8.0, white(0.06 * a));
            }
            let base = r.y + r.h / 2.0 + 4.5;
            if current {
                p.triangle(Rect::new(r.x + 12.0, r.y + r.h / 2.0 - 5.0, 9.0, 10.0), 1.0, accent(a));
            } else {
                let n = (i + 1).to_string();
                let nw = p.measure(&n, 11.0);
                p.text(r.x + 26.0 - nw, base, &n, 11.0, white(0.4 * a));
            }
            let c = if current { accent(a) } else { white(0.88 * a) };
            p.text_fit(r.x + 36.0, base, name, 13.0, r.w - 48.0, c);
        }
        if v.list.len() > l.fit {
            let track = Rect::new(l.panel.x + l.panel.w - 6.0, l.first.y, 3.0, l.fit as f32 * ITEM_H);
            let k = track.h / v.list.len() as f32;
            let bar = Rect::new(track.x, track.y + self.scroll as f32 * k, 3.0, (l.fit as f32 * k).max(12.0));
            p.rect(bar, 1.5, white(0.3 * a));
        }
    }
}

/// Background of a panel.
fn card(p: &mut Painter, r: Rect, a: f32) {
    p.rect(r, 14.0, rgba(0x17181c, 0.96 * a));
}

/// The chapter playing at `t`.
pub fn chapter_at(chapters: &[Chapter], t: Micros) -> Option<&Chapter> {
    chapters[..chapters.partition_point(|c| c.start <= t)].last()
}

fn paint_info(p: &mut Painter, lines: &[String], controls: f32) {
    let w = lines.iter().map(|l| p.measure(l, 12.5)).fold(0.0, f32::max);
    let r = Rect::new(PAD, 14.0 + 50.0 * controls, w + 24.0, lines.len() as f32 * 18.0 + 16.0);
    p.rect(r, 8.0, black(0.66));
    for (i, l) in lines.iter().enumerate() {
        p.text(r.x + 12.0, r.y + 21.0 + i as f32 * 18.0, l, 12.5, white(0.94));
    }
}

const HELP: [(&str, &str); 26] = [
    ("Space, K", "ijro / pauza"),
    ("\u{2190} \u{2192}", "qisqa sakrash"),
    ("Shift+\u{2190} \u{2192}, J L", "uzoq sakrash"),
    ("Ctrl+\u{2190} \u{2192}", "oldingi / keyingi bob"),
    (", .", "bitta kadr orqaga / oldinga"),
    ("0-9, Home", "0-90 % ga, boshiga"),
    ("N P", "keyingi / oldingi video"),
    ("R", "takrorlash rejimi"),
    ("X", "aralash ijro"),
    ("B", "A-B bo\u{2018}lakni takrorlash"),
    ("Tab", "videolar ro\u{2018}yxati"),
    ("[ ] \\", "sekinroq, tezroq, odatdagi tezlik"),
    ("\u{2191} \u{2193}, M", "ovoz, ovozsiz"),
    ("A", "keyingi audio trek"),
    ("V, Shift+V", "subtitr, keyingi subtitr"),
    ("G H", "subtitr ertaroq / kechroq"),
    ("Z", "ekranga joylash"),
    ("Ctrl + \u{2212} 0, Ctrl+g\u{2018}ildirak", "kattalashtirish"),
    ("T", "90\u{00b0} burish"),
    ("C", "kadrni rasmga olish"),
    ("I", "texnik ma\u{2019}lumot"),
    ("S", "sozlamalar"),
    ("F", "to\u{2018}liq ekran"),
    ("Ctrl+O, Ctrl+N", "ochish, yangi oyna"),
    ("F1, ?", "shu yordam"),
    ("Q, Esc", "chiqish"),
];

fn paint_help(p: &mut Painter, w: f32, h: f32, a: f32) {
    // Two columns when there is room, and smaller type in low windows.
    let columns = if w >= 760.0 { 2 } else { 1 };
    let per_column = HELP.len().div_ceil(columns);
    let line = ((h - 90.0) / per_column as f32).clamp(9.0, 26.0);
    let size = (line * 0.52).clamp(6.0, 13.0);
    let (key_w, text_w) = (size * 13.5, size * 19.0);
    let (cw, ch) = ((key_w + text_w) * columns as f32 + 40.0, line * per_column as f32 + 60.0);
    let r = Rect::new((w - cw) / 2.0, ((h - ch) / 2.0).max(4.0), cw, ch);
    card(p, r, a);
    p.text(r.x + 20.0, r.y + 30.0, "Klavishlar", 15.0, white(0.96 * a));
    for (i, (key, what)) in HELP.iter().enumerate() {
        let x = r.x + 20.0 + (i / per_column) as f32 * (key_w + text_w);
        let y = r.y + 40.0 + ((i % per_column) as f32 + 0.68) * line;
        p.text_fit(x, y, key, size, key_w - 8.0, accent(a));
        p.text_fit(x + key_w, y, what, size, text_w - 8.0, white(0.85 * a));
    }
}

fn ease(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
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

fn paint_caption(p: &mut Painter, text: &str, w: f32, h: f32, lift: f32, scale: f32, boxed: bool) {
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

fn paint_flash(p: &mut Painter, f: &Flash, t: f32, w: f32, h: f32) {
    // Pops in slightly larger and fades out.
    let a = (1.0 - t).powf(1.5);
    let grow = 1.0 + 0.25 * t;
    let (cx, cy) = (w / 2.0, h / 2.0);
    match f {
        Flash::Play | Flash::Pause => {
            let r = 34.0 * grow;
            p.circle(cx, cy, r, black(0.5 * a));
            let k = grow;
            if matches!(f, Flash::Play) {
                p.triangle(Rect::new(cx - 9.0 * k, cy - 13.0 * k, 24.0 * k, 26.0 * k), 1.0, white(a));
            } else {
                p.rect(Rect::new(cx - 10.0 * k, cy - 12.0 * k, 7.0 * k, 24.0 * k), 2.0, white(a));
                p.rect(Rect::new(cx + 3.0 * k, cy - 12.0 * k, 7.0 * k, 24.0 * k), 2.0, white(a));
            }
        }
        Flash::Text(s) => {
            let a = if t < 0.6 { 1.0 } else { 1.0 - (t - 0.6) / 0.4 };
            let room = (w - 52.0).max(1.0);
            let tw = p.measure(s, 16.0).min(room);
            let b = Rect::new(cx - tw / 2.0 - 18.0, h * 0.18, tw + 36.0, 38.0);
            p.rect(b, 19.0, rgba(0x15161a, 0.82 * a));
            p.text_fit(b.x + 18.0, b.y + 25.0, s, 16.0, room, white(a));
        }
    }
}

fn skip_icon(p: &mut Painter, r: Rect, dir: f32, c: Color) {
    // Two chevron-like triangles (⏪ / ⏩).
    let (cx, cy) = r.center();
    let s = 8.0;
    let x0 = cx - s;
    p.triangle(Rect::new(x0, cy - 6.0, s, 12.0), dir, c);
    p.triangle(Rect::new(x0 + s, cy - 6.0, s, 12.0), dir, c);
}

fn track_icon(p: &mut Painter, r: Rect, dir: f32, c: Color) {
    // A triangle against a bar.
    let (cx, cy) = r.center();
    p.triangle(Rect::new(cx - 5.0 - dir, cy - 6.0, 10.0, 12.0), dir, c);
    p.rect(Rect::new(cx + dir * 6.0 - 1.0, cy - 6.0, 2.0, 12.0), 1.0, c);
}

fn list_icon(p: &mut Painter, r: Rect, c: Color) {
    let (cx, cy) = r.center();
    for dy in [-5.0, 0.0, 5.0] {
        p.rect(Rect::new(cx - 8.0, cy + dy - 1.0, 2.0, 2.0), 1.0, c);
        p.rect(Rect::new(cx - 4.0, cy + dy - 1.0, 12.0, 2.0), 1.0, c);
    }
}

fn camera_icon(p: &mut Painter, r: Rect, c: Color) {
    let (cx, cy) = r.center();
    // Body outline, viewfinder and lens.
    let (x, y, bw, bh, t) = (cx - 9.0, cy - 5.0, 18.0, 12.0, 2.0);
    p.rect(Rect::new(x, y, bw, t), 1.0, c);
    p.rect(Rect::new(x, y + bh - t, bw, t), 1.0, c);
    p.rect(Rect::new(x, y + t, t, bh - 2.0 * t), 0.0, c);
    p.rect(Rect::new(x + bw - t, y + t, t, bh - 2.0 * t), 0.0, c);
    p.rect(Rect::new(cx - 3.5, y - 2.5, 7.0, 2.5), 1.0, c);
    p.circle(cx, cy + 1.0, 2.6, c);
}

fn repeat_icon(p: &mut Painter, r: Rect, mode: Repeat, a: f32) {
    let (cx, cy) = r.center();
    match mode {
        Repeat::Next | Repeat::Stop => {
            // An arrow, running into a bar when playback stops at the end.
            let c = white(0.95 * a);
            p.rect(Rect::new(cx - 8.0, cy - 1.0, 11.0, 2.0), 1.0, c);
            p.triangle(Rect::new(cx + 1.0, cy - 5.0, 7.0, 10.0), 1.0, c);
            if mode == Repeat::Stop {
                p.rect(Rect::new(cx + 9.0, cy - 6.0, 2.0, 12.0), 1.0, c);
            }
        }
        Repeat::All | Repeat::One => {
            let c = accent(a);
            // Two half loops, each ending in an arrowhead.
            p.rect(Rect::new(cx - 9.0, cy - 6.0, 13.0, 2.0), 1.0, c);
            p.rect(Rect::new(cx - 9.0, cy - 6.0, 2.0, 7.0), 1.0, c);
            p.triangle(Rect::new(cx + 3.0, cy - 9.0, 6.0, 8.0), 1.0, c);
            p.rect(Rect::new(cx - 4.0, cy + 4.0, 13.0, 2.0), 1.0, c);
            p.rect(Rect::new(cx + 7.0, cy - 1.0, 2.0, 7.0), 1.0, c);
            p.triangle(Rect::new(cx - 9.0, cy + 1.0, 6.0, 8.0), -1.0, c);
            if mode == Repeat::One {
                // The number sits on a dot, clear of the loop.
                p.circle(cx + 10.0, cy - 9.0, 6.0, c);
                let tw = p.measure("1", 9.5);
                p.text(cx + 10.0 - tw / 2.0, cy - 5.6, "1", 9.5, white(a));
            }
        }
    }
}

fn speaker_icon(p: &mut Painter, r: Rect, muted: bool, volume: f32, c: Color) {
    let (cx, cy) = r.center();
    let x = cx - 9.0;
    p.rect(Rect::new(x, cy - 3.5, 5.0, 7.0), 1.0, c);
    p.triangle(Rect::new(x + 2.0, cy - 8.0, 8.0, 16.0), -1.0, c);
    if muted {
        let dim = [c[0], c[1], c[2], c[3] * 0.9];
        p.text(cx + 2.0, cy + 5.0, "×", 15.0, dim);
    } else {
        // Sound waves as ring segments peeking out from behind the cone.
        if volume > 0.0 {
            p.rect(Rect::new(cx + 3.0, cy - 3.0, 2.0, 6.0), 1.0, c);
        }
        if volume > 0.5 {
            p.rect(Rect::new(cx + 7.0, cy - 6.0, 2.0, 12.0), 1.0, c);
        }
        if volume > 1.0 {
            p.rect(Rect::new(cx + 11.0, cy - 8.0, 2.0, 16.0), 1.0, accent(c[3]));
        }
    }
}

fn gear_icon(p: &mut Painter, r: Rect, c: Color) {
    let (cx, cy) = r.center();
    // Eight teeth around a ring.
    for k in 0..8 {
        let ang = k as f32 * std::f32::consts::FRAC_PI_4;
        p.circle(cx + 7.6 * ang.cos(), cy + 7.6 * ang.sin(), 2.1, c);
    }
    p.ring(cx, cy, 7.0, 3.2, c);
}

fn fullscreen_icon(p: &mut Painter, r: Rect, inside: bool, c: Color) {
    // Four corner brackets: arms point inward for "enter", outward for "leave".
    let (cx, cy) = r.center();
    let (t, l) = (2.0, 6.0);
    let reach = if inside { 3.0 } else { 8.0 };
    for (sx, sy) in [(-1.0f32, -1.0f32), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
        let (kx, ky) = (cx + sx * reach, cy + sy * reach);
        // Direction the arms extend from the corner.
        let (dx, dy) = if inside { (sx, sy) } else { (-sx, -sy) };
        let hx = if dx > 0.0 { kx } else { kx - l };
        let vy = if dy > 0.0 { ky } else { ky - l };
        p.rect(Rect::new(hx - if dx > 0.0 { t / 2.0 } else { -t / 2.0 }, ky - t / 2.0, l, t), 1.0, c);
        p.rect(Rect::new(kx - t / 2.0, vy - if dy > 0.0 { t / 2.0 } else { -t / 2.0 }, t, l), 1.0, c);
    }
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

    #[test]
    fn settings_panel_choices_are_hit() {
        let mut o = Osd::new();
        o.size = (1280.0, 720.0);
        o.toggle_settings();
        o.rows = vec![(Setting::SeekShort, 5), (Setting::AudioTrack, 7), (Setting::SeekMode, 3)];
        let counts = [5, 7, 3];
        let pl = panel_layout(o.size, &counts);
        for (r, (id, n)) in o.rows.clone().into_iter().enumerate() {
            for i in 0..n {
                let (x, y) = pl.rows[r][i].center();
                assert_eq!(o.hit(x, y), Hit::Choice(id, i as u8));
            }
        }
        let (x, y) = pl.tabs[2].center();
        assert_eq!(o.hit(x, y), Hit::Tab(2));
        assert_eq!(o.hit(pl.panel.x + 5.0, pl.panel.y + 5.0), Hit::Panel);
        let l = layout(o.size);
        let (x, y) = l.gear.center();
        assert_eq!(o.hit(x, y), Hit::Gear);
        // Panel fits inside the window even when small.
        let small = panel_layout((320.0, 640.0), &counts);
        assert!(small.panel.x >= 0.0 && small.panel.x + small.panel.w <= 320.0);
    }

    #[test]
    fn playlist_scrolls_and_its_items_are_hit() {
        let mut o = Osd::new();
        o.size = (1280.0, 720.0);
        o.toggle_list(Some(90), 100);
        let l = list_layout(o.size, 100);
        let (x, y) = l.first.center();
        let Hit::Item(top) = o.hit(x, y) else { panic!("an item") };
        assert!(top <= 90 && 90 < top + l.fit, "the current video is in view");
        o.scroll_list(1000);
        assert_eq!(o.hit(x, y), Hit::Item(100 - l.fit));
        o.scroll_list(-1000);
        assert_eq!(o.hit(x, y + ITEM_H), Hit::Item(1));
        // Short lists: nothing below the last item, and only one panel at a time.
        o.items = 2;
        assert_ne!(o.hit(x, list_layout(o.size, 2).first.y + 2.5 * ITEM_H), Hit::Item(2));
        o.toggle_settings();
        assert!(!o.list_open && o.close_panels() && !o.close_panels());
    }

    #[test]
    fn controls_never_overlap() {
        for w in [240, 379, 380, 539, 540, 599, 600, 759, 760, 1280, 3840] {
            let l = layout((w as f32, 400.0));
            let mut row: Vec<Rect> =
                [l.previous, l.back, l.play, l.forward, l.next, l.mute, l.volume, l.repeat, l.list, l.shot, l.gear, l.fullscreen]
                    .into_iter()
                    .filter(|r| r.w > 0.0)
                    .collect();
            // "0:00:00  /  0:00:00" at 13 px.
            row.push(Rect::new(l.time_x, l.row_y, if w < 380 { 60.0 } else { 130.0 }, 1.0));
            row.sort_by(|a, b| a.x.total_cmp(&b.x));
            for pair in row.windows(2) {
                assert!(pair[0].x + pair[0].w <= pair[1].x + 0.01, "width {w}: {pair:?}");
            }
            assert!(row.last().unwrap().x + row.last().unwrap().w <= w as f32);
        }
    }

    #[test]
    fn finds_the_current_chapter() {
        let c = |start| Chapter { start, title: String::new() };
        let list = [c(10), c(20)];
        assert_eq!(chapter_at(&list, 5), None);
        assert_eq!(chapter_at(&list, 10).map(|c| c.start), Some(10));
        assert_eq!(chapter_at(&list, 99).map(|c| c.start), Some(20));
    }

    #[test]
    fn hit_testing_follows_layout() {
        let mut o = Osd::new();
        o.size = (1280.0, 720.0);
        let l = layout(o.size);
        let (x, y) = l.play.center();
        assert_eq!(o.hit(x, y), Hit::Play);
        let (x, y) = l.seek.center();
        assert_eq!(o.hit(x, y), Hit::Seek);
        assert_eq!(o.hit(640.0, 360.0), Hit::Video);
        assert_eq!(o.hit(5.0, 20.0), Hit::TopBar);
        assert!((o.seek_fraction(l.seek.x + l.seek.w / 2.0) - 0.5).abs() < 1e-3);
        // Hidden controls are not clickable.
        o.shown = 0.0;
        let (x, y) = l.play.center();
        assert_eq!(o.hit(x, y), Hit::Video);
    }

    #[test]
    fn controls_fade_out_when_idle_but_stay_while_paused() {
        let mut o = Osd::new();
        let later = Instant::now() + IDLE + Duration::from_secs(1);
        let (_, _) = o.tick(true, later);
        assert_eq!(o.shown, 1.0);
        o.tick(false, later + Duration::from_millis(16));
        o.tick(false, later + Duration::from_secs(1));
        assert_eq!(o.shown, 0.0);
        assert!(!o.tick(false, later + Duration::from_secs(2)).0, "no redraws once hidden");
    }
}
