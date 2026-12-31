//! The interface: what is where, what the pointer is over, animation and
//! painting.
//!
//! Everything is in logical pixels. The controls fade in when the pointer
//! moves and fade out after a short idle time while playing; when hidden
//! nothing is drawn, so playback costs no more than without a UI.

mod bar;
#[cfg(test)]
mod gallery;
mod list;
mod menu;
mod messages;
mod panel;
mod range;
mod theme;
pub mod welcome;

use std::time::{Duration, Instant};

use velo_core::{Chapter, Micros};
use velo_render::Turn;
use velo_render::ui::{Painter, Rect};

pub use bar::{chapter_at, frame, peek_step};
pub use list::Cover;
pub use menu::{Do, Item, first as first_menu, turns as turn_items};
pub use messages::{Flash, paint_captions};
pub use panel::{Kind, Row, tab};
#[cfg(test)]
pub use panel::{TABS, option_room, tab_room};
pub use range::{STRIP, times as strip_times};
pub use theme::{format_speed, format_time};

use crate::playlist::Repeat;
use bar::{BOTTOM_H, layout};
use theme::*;

const IDLE: Duration = Duration::from_millis(2500);
const FADE: f32 = 0.16; // seconds for a full fade
const FLASH: Duration = Duration::from_millis(900);
/// Room left under panels, so the time shown over the seek bar stays clear.
const PANEL_BOTTOM: f32 = 126.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    None,
    Video,
    TopBar,
    Seek,
    /// The time at the right end of the seek bar.
    Length,
    Play,
    Back,
    Forward,
    Mute,
    Volume,
    Fullscreen,
    Minimize,
    Maximize,
    Close,
    Gear,
    Speed,
    Subtitles,
    Previous,
    Next,
    Repeat,
    List,
    /// Saves the picture on screen as an image.
    Shot,
    /// Sets the start of the A-B range, then its end, then clears both.
    Range,
    /// The A (`false`) or B (`true`) mark on the seek bar.
    Mark(bool),
    /// The frames of the A-B range.
    Strip,
    /// A video in the playlist panel.
    Item(usize),
    Shuffle,
    /// A tab of the settings panel.
    Tab(u8),
    /// A choice in the settings panel: (row, option).
    Choice(Setting, u8),
    Slider(Setting),
    /// An item of the right-button menu, or (`true`) of the one beside it.
    Menu(bool, usize),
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
    Shuffle,
    Speed,
    Aspect,
    Rotation,
    Mirror,
    Brightness,
    Contrast,
    Saturation,
    VolumeStep,
    AudioTrack,
    SubTrack,
    SubSize,
    SubBox,
    SubDelay,
    Language,
}

impl Hit {
    /// Parts of the controls; the pointer resting on them keeps them shown.
    fn is_control(self) -> bool {
        !matches!(self, Hit::None | Hit::Video)
    }

    /// Something that reacts to a click, so the pointer becomes a hand.
    pub fn is_button(self) -> bool {
        !matches!(self, Hit::None | Hit::Video | Hit::TopBar | Hit::Panel)
    }
}

/// What the controls show; filled in by the player each frame.
#[derive(Default)]
pub struct View<'a> {
    pub size: (f32, f32),
    pub position: Micros,
    pub duration: Option<Micros>,
    /// What is sent now is all there is.
    pub live: bool,
    /// Show the time left instead of the length.
    pub remaining: bool,
    pub paused: bool,
    pub volume: f32,
    pub muted: bool,
    pub fullscreen: bool,
    pub maximized: bool,
    pub title: &'a str,
    pub subtitle: &'a str,
    /// Seconds the back and forward buttons skip.
    pub skip: u32,
    pub subtitles_on: bool,
    /// Rows of the open settings tab.
    pub rows: Vec<Row>,
    pub repeat: Repeat,
    pub shuffle: bool,
    /// File names of the playlist, and which one is playing.
    pub list: &'a [String],
    pub list_at: Option<usize>,
    /// Covers of the items in view, see [`Osd::visible_items`].
    pub covers: Vec<Cover>,
    /// Item whose preview is playing, and the size of that picture.
    pub preview: Option<(usize, (u32, u32))>,
    /// Tiles with the frames of the A-B range, as far as they are there.
    pub strip: [Option<usize>; STRIP],
    /// Picture for the time under the pointer on the seek bar, and its shape
    /// (width / height) before `turn`.
    pub peek: Option<(usize, f32)>,
    /// How the user has turned the picture.
    pub turn: Turn,
    pub chapters: &'a [Chapter],
    /// Loop points: start, and end once it is set.
    pub loop_ab: Option<(Micros, Option<Micros>)>,
    /// Technical details to show, one per line; empty when switched off.
    pub info: Vec<String>,
    /// Playback speed (1.0 = normal).
    pub speed: f64,
    /// Seconds for which nothing has come over the network.
    pub waits: Option<f32>,
}

pub struct Osd {
    shown: f32,
    last_tick: Instant,
    active_until: Instant,
    pub pointer: Option<(f32, f32)>,
    pub hover: Hit,
    pub scrubbing: bool,
    pub adjusting_volume: bool,
    /// The slider of the settings being dragged.
    pub sliding: Option<Setting>,
    /// The A (`false`) or B (`true`) mark is being dragged.
    pub marking: Option<bool>,
    flash: Option<(Flash, Instant)>,
    size: (f32, f32),
    /// The video is long enough for times with hours.
    long: bool,
    pub settings_open: bool,
    pub tab: u8,
    pub list_open: bool,
    /// First item shown in the playlist panel, and how far a finger has
    /// dragged the list towards the next one.
    scroll: usize,
    dragged: f32,
    pub help_open: bool,
    /// The right-button menu, while it is open.
    pub menu: Option<menu::Menu>,
    /// Offer to minimize and maximize the window, not only to close it.
    pub window_buttons: bool,
    /// Shape of the panels when last painted, for hit testing: the number of
    /// choices of each row, 0 for a slider.
    rows: Vec<(Setting, usize)>,
    items: usize,
    /// Where the A and B marks and the frames between them were last painted.
    marks: [Option<f32>; 2],
    strip: Option<range::Strip>,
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
            sliding: None,
            marking: None,
            flash: None,
            size: (1.0, 1.0),
            long: false,
            settings_open: false,
            tab: 0,
            list_open: false,
            scroll: 0,
            dragged: 0.0,
            help_open: false,
            menu: None,
            window_buttons: true,
            rows: Vec::new(),
            items: 0,
            marks: [None; 2],
            strip: None,
        }
    }

    /// Shows the controls for a while (pointer moved, key pressed...).
    pub fn poke(&mut self) {
        self.active_until = Instant::now() + IDLE;
    }

    /// Shows the controls, or hides them if they are there (a tap).
    pub fn toggle(&mut self) {
        let now = Instant::now();
        self.active_until = if self.shown > 0.5 && now < self.active_until { now } else { now + IDLE };
    }

    pub fn flash(&mut self, f: Flash) {
        self.flash = Some((f, Instant::now()));
    }

    /// Whether anything but the picture (and subtitles) is on screen.
    pub fn visible(&self) -> bool {
        self.shown > 0.0 || self.flash.is_some()
    }

    fn panel_open(&self) -> bool {
        self.settings_open || self.list_open || self.help_open || self.menu.is_some()
    }

    /// Closes whatever panel is open; `false` if none was.
    pub fn close_panels(&mut self) -> bool {
        let open = self.panel_open();
        (self.settings_open, self.list_open, self.help_open) = (false, false, false);
        self.menu = None;
        open
    }

    pub fn toggle_settings(&mut self) {
        let open = !self.settings_open;
        self.close_panels();
        self.settings_open = open;
    }

    /// Opens the settings at `tab`, or closes them if that is what they show.
    pub fn toggle_tab(&mut self, tab: u8) {
        let open = !(self.settings_open && self.tab == tab);
        self.close_panels();
        self.settings_open = open;
        self.tab = tab;
    }

    pub fn toggle_help(&mut self) {
        let open = !self.help_open;
        self.close_panels();
        self.help_open = open;
    }

    fn dragging(&self) -> bool {
        self.scrubbing || self.adjusting_volume || self.sliding.is_some() || self.marking.is_some()
    }

    /// Notes the window size, whether times have hours, the length of the
    /// playlist and the rows of the settings, which decide where everything is.
    pub fn arrange(&mut self, size: (f32, f32), long: bool, items: usize, rows: &[Row]) {
        self.size = size;
        self.long = long;
        self.items = items;
        self.rows = rows.iter().map(|r| (r.id, r.choices())).collect();
        self.scroll_list(0);
        // Things also move under a pointer that rests: a list scrolls, a panel
        // opens, the window grows.
        if let Some((x, y)) = self.pointer.filter(|_| !self.dragging()) {
            self.hover = self.hit(x, y);
        }
    }

    fn layout(&self) -> bar::Layout {
        layout(self.size, self.long)
    }

    /// Left edge of the open panel, or the right edge of the free space.
    /// `None` while something covers the whole width.
    fn free_right(&self) -> Option<f32> {
        if self.help_open {
            None
        } else if self.list_open {
            Some(list::layout(self.size, self.items).panel.x - 10.0)
        } else if self.settings_open {
            Some(self.settings_layout().panel.x - 10.0)
        } else {
            Some(self.size.0 - PAD)
        }
    }

    pub fn hit(&self, x: f32, y: f32) -> Hit {
        if let Some(h) = self.hit_control(x, y).filter(|_| self.shown > 0.05) {
            return h;
        }
        if x >= 0.0 && y >= 0.0 && x < self.size.0 && y < self.size.1 { Hit::Video } else { Hit::None }
    }

    fn hit_control(&self, x: f32, y: f32) -> Option<Hit> {
        // What is on top first.
        if let Some(m) = &self.menu {
            // Everything else only closes it.
            return self.hit_menu(m, x, y);
        }
        if self.settings_open
            && let Some(h) = self.hit_settings(x, y)
        {
            return Some(h);
        }
        if self.list_open
            && let Some(h) = self.hit_list(x, y)
        {
            return Some(h);
        }
        if let Some(end) = self.mark_at(x, y) {
            return Some(Hit::Mark(end));
        }
        if self.strip.as_ref().is_some_and(|s| s.card.contains(x, y)) {
            return Some(Hit::Strip);
        }
        if let Some(h) = frame(self.size.0, self.window_buttons).hit(x, y) {
            return Some(h);
        }
        let l = self.layout();
        [
            (l.play, Hit::Play),
            (l.previous, Hit::Previous),
            (l.back, Hit::Back),
            (l.forward, Hit::Forward),
            (l.next, Hit::Next),
            (l.mute, Hit::Mute),
            (l.volume.grow(4.0), Hit::Volume),
            (l.speed, Hit::Speed),
            (l.range, Hit::Range),
            (l.shot, Hit::Shot),
            (l.subtitles, Hit::Subtitles),
            (l.list, Hit::List),
            (l.gear, Hit::Gear),
            (l.fullscreen, Hit::Fullscreen),
            (l.length, Hit::Length),
            (l.seek.grow(3.0), Hit::Seek),
            (l.top, Hit::TopBar),
        ]
        .into_iter()
        .find(|(r, _)| r.contains(x, y))
        .map(|(_, h)| h)
    }

    /// The mark under the pointer: `false` for A, `true` for B.
    fn mark_at(&self, x: f32, y: f32) -> Option<bool> {
        let bar = self.layout().seek.center().1;
        if !(bar - 26.0..bar + 9.0).contains(&y) {
            return None;
        }
        let far = |m: Option<f32>| m.map(|m| (x - m).abs()).filter(|&d| d <= 9.0);
        match self.marks.map(far) {
            [None, None] => None,
            // Close together: A is taken from the left, B from the right.
            [Some(_), Some(_)] => Some(x * 2.0 > self.marks[0]? + self.marks[1]?),
            [a, _] => Some(a.is_none()),
        }
    }

    /// Fraction 0..1 along the seek bar for pointer x.
    pub fn seek_fraction(&self, x: f32) -> f32 {
        let s = self.layout().seek;
        ((x - s.x) / s.w).clamp(0.0, 1.0)
    }

    pub fn volume_fraction(&self, x: f32) -> f32 {
        let v = self.layout().volume;
        ((x - v.x) / v.w).clamp(0.0, 1.0)
    }

    fn wanted(&self, paused: bool, now: Instant) -> f32 {
        let keep = paused || self.panel_open() || self.dragging() || self.hover.is_control() || now < self.active_until;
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
        } else if target == 1.0 && !paused && !self.panel_open() && !self.dragging() && !self.hover.is_control() {
            next = Some(self.active_until.max(now));
        }
        if let Some((_, at)) = &self.flash {
            redraw = true;
            if now - *at >= FLASH {
                self.flash = None;
            } else {
                next = Some(next.map_or(frame, |n| n.min(frame)));
            }
        }
        (redraw, next)
    }

    /// Draws everything. `captions` draws the subtitles, which lie under it, and
    /// is told how much is to stay free at the bottom.
    pub fn paint(&mut self, p: &mut Painter, v: &View, captions: impl FnOnce(&mut Painter, f32)) {
        let (w, h) = v.size;
        let l = self.layout();
        let a = ease(self.shown);
        let along = |at: Micros| {
            v.duration.filter(|&d| d > 0).map(|d| l.seek.x + l.seek.w * (at as f32 / d as f32).clamp(0.0, 1.0))
        };
        self.marks = [v.loop_ab.and_then(|r| along(r.0)), v.loop_ab.and_then(|r| r.1).and_then(along)];
        self.strip = match (self.marks, self.free_right()) {
            ([Some(x0), Some(x1)], Some(right)) => range::layout(v.size, (x0 + x1) / 2.0, right),
            _ => None,
        };

        // Above the controls while those are shown.
        captions(p, (BOTTOM_H + 16.0 + self.strip.as_ref().map_or(0.0, |s| s.card.h + 4.0)) * a);
        if let Some(t) = v.waits {
            let r = 24.0;
            p.circle(w / 2.0, h / 2.0, r * 1.7, black(0.55));
            messages::paint_wait(p, (w / 2.0, h / 2.0), r, t, 1.0);
        }
        if let Some((f, at)) = &self.flash {
            let t = at.elapsed().as_secs_f32() / FLASH.as_secs_f32();
            messages::paint_flash(p, f, t.min(1.0), v.size);
        }
        if !v.info.is_empty() {
            messages::paint_info(p, &v.info, a);
        }
        if a <= 0.0 {
            return;
        }

        // Scrims keep white controls readable on bright video.
        p.gradient(l.bottom, 0.0, black(0.8 * a), 0.0, 1.0);
        p.gradient(Rect::new(0.0, 0.0, w, bar::TOP_H + 24.0), 0.0, black(0.62 * a), 1.0, 0.0);
        self.paint_title(p, v, a);
        self.paint_seek(p, &l, v, a);
        self.paint_buttons(p, &l, v, a);
        if !self.panel_open()
            && let Some((r, text)) = self.tooltip(&l, v)
        {
            // Above the seek bar, so it never covers it.
            label(p, r.center().0, l.seek.y - 28.0, w, &text, a);
        }
        self.paint_strip(p, v, a);
        if self.settings_open {
            self.paint_settings(p, &v.rows, a);
        }
        if self.list_open {
            self.paint_list(p, v, a);
        }
        if self.help_open {
            messages::paint_help(p, w, h, a);
        }
        // Last, so nothing covers the time under the pointer.
        self.paint_peek(p, &l, v, a);
        if let Some(m) = &self.menu {
            self.paint_menu(p, m, a);
        }
    }

    /// The time under the pointer when it rests on the seek bar, in steps:
    /// pictures are made for so many places only.
    pub fn peeked(&self, duration: Micros) -> Option<Micros> {
        let (x, _) = self.pointer.filter(|_| self.hover == Hit::Seek && !self.scrubbing)?;
        let step = peek_step(duration);
        let at = (duration as f64 * self.seek_fraction(x) as f64) as Micros;
        Some(at / step * step)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_can_be_taken_hold_of() {
        let mut o = Osd::new();
        o.size = (1280.0, 720.0);
        let y = o.layout().seek.center().1;
        assert_eq!(o.hit(300.0, y), Hit::Seek);
        o.marks = [Some(300.0), None];
        assert_eq!(o.hit(304.0, y - 15.0), Hit::Mark(false));
        o.marks = [Some(300.0), Some(600.0)];
        assert_eq!((o.hit(300.0, y), o.hit(595.0, y), o.hit(450.0, y)), (Hit::Mark(false), Hit::Mark(true), Hit::Seek));
        // On top of each other both can still be reached.
        o.marks = [Some(300.0), Some(302.0)];
        assert_eq!((o.hit(296.0, y), o.hit(306.0, y)), (Hit::Mark(false), Hit::Mark(true)));
    }

    #[test]
    fn hit_testing_follows_layout() {
        let mut o = Osd::new();
        o.size = (1280.0, 720.0);
        let l = o.layout();
        let (x, y) = l.play.center();
        assert_eq!(o.hit(x, y), Hit::Play);
        let (x, y) = l.seek.center();
        assert_eq!(o.hit(x, y), Hit::Seek);
        assert_eq!(o.hit(l.gear.center().0, l.gear.center().1), Hit::Gear);
        assert_eq!(o.hit(1275.0 - 25.0, 30.0), Hit::Close);
        assert_eq!(o.hit(640.0, 360.0), Hit::Video);
        assert_eq!(o.hit(5.0, 20.0), Hit::TopBar);
        assert!((o.seek_fraction(l.seek.x + l.seek.w / 2.0) - 0.5).abs() < 1e-3);
        // Hidden controls are not clickable.
        o.shown = 0.0;
        let (x, y) = l.play.center();
        assert_eq!(o.hit(x, y), Hit::Video);
    }

    #[test]
    fn a_tab_opens_changes_and_closes_the_settings() {
        let mut o = Osd::new();
        o.toggle_tab(tab::SUBTITLES);
        assert!(o.settings_open && o.tab == tab::SUBTITLES);
        o.toggle_tab(tab::PLAYBACK);
        assert!(o.settings_open && o.tab == tab::PLAYBACK);
        o.toggle_tab(tab::PLAYBACK);
        assert!(!o.settings_open);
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
        assert!(!o.visible());
        assert!(!o.tick(false, later + Duration::from_secs(2)).0, "no redraws once hidden");
    }
}
