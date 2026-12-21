//! On-screen controls: layout, hit testing, animation and painting.
//!
//! Everything is in logical pixels. The controls fade in when the pointer
//! moves and fade out after a short idle time while playing; when hidden
//! nothing is drawn, so playback costs no more than without a UI.

use std::time::{Duration, Instant};

use velo_core::Micros;
use velo_render::ui::{Color, Painter, Rect, rgba};

use crate::settings::{LONG_STEPS, SHORT_STEPS, SeekMode, Settings, VOLUME_STEPS};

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
    /// A choice in the settings panel: (row, option).
    Choice(u8, u8),
    /// Elsewhere inside the settings panel.
    Panel,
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
    pub settings: &'a Settings,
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
    back: Rect,
    play: Rect,
    forward: Rect,
    mute: Rect,
    volume: Rect,
    time_x: f32,
    row_y: f32,
    fullscreen: Rect,
    gear: Rect,
    close: Rect,
}

fn layout((w, h): (f32, f32)) -> Layout {
    let row_y = h - 34.0;
    let btn = |x: f32| Rect::new(x, row_y - BTN / 2.0, BTN, BTN);
    let back = btn(PAD - 8.0);
    let play = btn(back.x + BTN);
    let forward = btn(play.x + BTN);
    let mute = btn(forward.x + BTN + 8.0);
    let volume = Rect::new(mute.x + BTN, row_y - 10.0, 84.0, 20.0);
    Layout {
        top: Rect::new(0.0, 0.0, w, TOP_H),
        bottom: Rect::new(0.0, h - BOTTOM_H, w, BOTTOM_H),
        seek: Rect::new(PAD, h - 76.0, (w - 2.0 * PAD).max(1.0), 20.0),
        back,
        play,
        forward,
        mute,
        volume,
        time_x: volume.x + volume.w + 18.0,
        row_y,
        fullscreen: btn(w - PAD + 8.0 - BTN),
        gear: btn(w - PAD + 8.0 - 2.0 * BTN),
        close: Rect::new(w - 12.0 - BTN, 12.0, BTN, BTN),
    }
}

const PANEL_W: f32 = 312.0;
const ROW_H: f32 = 60.0;
const PANEL_PAD: f32 = 16.0;

/// Rows of the settings panel: title and option labels.
fn panel_rows() -> [(&'static str, Vec<String>); 4] {
    let secs = |s: u32| if s >= 60 && s % 60 == 0 { format!("{}m", s / 60) } else { format!("{s}s") };
    [
        ("Sakrash  \u{2190} \u{2192}", SHORT_STEPS.iter().map(|&s| secs(s)).collect()),
        ("Uzoq sakrash  Shift / J L", LONG_STEPS.iter().map(|&s| secs(s)).collect()),
        ("Seek rejimi", SeekMode::ALL.iter().map(|m| m.label().to_string()).collect()),
        ("Ovoz qadami  \u{2191} \u{2193}", VOLUME_STEPS.iter().map(|v| format!("{v}%")).collect()),
    ]
}

/// Which option of each row is selected.
fn selected(s: &Settings) -> [Option<usize>; 4] {
    [
        SHORT_STEPS.iter().position(|&v| v == s.seek_short),
        LONG_STEPS.iter().position(|&v| v == s.seek_long),
        SeekMode::ALL.iter().position(|&m| m == s.seek_mode),
        VOLUME_STEPS.iter().position(|&v| v == s.volume_step),
    ]
}

struct PanelLayout {
    panel: Rect,
    /// Segment rects per row.
    rows: Vec<Vec<Rect>>,
}

fn panel_layout((w, h): (f32, f32)) -> PanelLayout {
    let rows = panel_rows();
    let ph = PANEL_PAD * 2.0 + 26.0 + ROW_H * rows.len() as f32;
    let panel = Rect::new((w - PAD - PANEL_W).max(8.0), (h - 92.0 - ph).max(8.0), PANEL_W.min(w - 16.0), ph);
    let inner_w = panel.w - 2.0 * PANEL_PAD;
    let rects = rows
        .iter()
        .enumerate()
        .map(|(r, (_, opts))| {
            let y = panel.y + PANEL_PAD + 26.0 + r as f32 * ROW_H + 22.0;
            let seg = inner_w / opts.len() as f32;
            (0..opts.len()).map(|i| Rect::new(panel.x + PANEL_PAD + i as f32 * seg, y, seg, 30.0)).collect()
        })
        .collect();
    PanelLayout { panel, rows: rects }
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
        }
    }

    /// Shows the controls for a while (pointer moved, key pressed...).
    pub fn poke(&mut self) {
        self.active_until = Instant::now() + IDLE;
    }

    pub fn flash(&mut self, f: Flash) {
        self.flash = Some((f, Instant::now()));
    }

    pub fn hit(&self, x: f32, y: f32) -> Hit {
        let l = layout(self.size);
        let shown = self.shown > 0.05;
        if shown && self.settings_open {
            let pl = panel_layout(self.size);
            for (r, row) in pl.rows.iter().enumerate() {
                for (i, rect) in row.iter().enumerate() {
                    if rect.contains(x, y) {
                        return Hit::Choice(r as u8, i as u8);
                    }
                }
            }
            if pl.panel.contains(x, y) {
                return Hit::Panel;
            }
        }
        if shown {
            for (r, h) in [
                (l.close, Hit::Close),
                (l.back, Hit::Back),
                (l.play, Hit::Play),
                (l.forward, Hit::Forward),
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
        let keep = paused || self.settings_open || self.scrubbing || self.adjusting_volume || self.hover.is_control() || now < self.active_until;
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
        } else if target == 1.0 && !paused && !self.settings_open && !self.scrubbing && !self.hover.is_control() {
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
            paint_caption(p, text, w, h, lift);
        }
        if let Some((f, at)) = &self.flash {
            let t = at.elapsed().as_secs_f32() / FLASH.as_secs_f32();
            paint_flash(p, f, t.min(1.0), w, h);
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
        let knob = if hot { 7.0 } else { 0.0 };
        if knob > 0.0 {
            p.circle(s.x + s.w * frac, s.y + s.h / 2.0, knob, white(a));
        }
        if hot && let (Some(hx), Some(d)) = (hover_x, v.duration) {
            let label = format_time((d as f64 * ((hx - s.x) / s.w) as f64) as Micros);
            let lw = p.measure(&label, 12.0) + 16.0;
            let bx = (hx - lw / 2.0).clamp(4.0, w - lw - 4.0);
            let b = Rect::new(bx, s.y - 30.0, lw, 22.0);
            p.rect(b, 6.0, rgba(0x15161a, 0.92 * a));
            p.text(b.x + 8.0, b.y + 15.5, &label, 12.0, white(a));
        }

        // Button row.
        let btn_bg = |p: &mut Painter, r: Rect, hit: Hit, me: &Osd| {
            if me.hover == hit {
                let (cx, cy) = r.center();
                p.circle(cx, cy, 18.0, white(0.14 * a));
            }
        };
        btn_bg(p, l.back, Hit::Back, self);
        btn_bg(p, l.play, Hit::Play, self);
        btn_bg(p, l.forward, Hit::Forward, self);
        btn_bg(p, l.mute, Hit::Mute, self);
        btn_bg(p, l.fullscreen, Hit::Fullscreen, self);
        btn_bg(p, l.gear, Hit::Gear, self);
        if self.settings_open {
            let (cx, cy) = l.gear.center();
            p.circle(cx, cy, 18.0, white(0.2 * a));
        }

        let fg = white(0.95 * a);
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
        let dw = p.text(x + pw, base, &format!("  /  {dur}"), 13.0, white(0.55 * a));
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

        if self.settings_open {
            self.paint_panel(p, v.settings, a);
        }
    }

    fn paint_panel(&self, p: &mut Painter, s: &Settings, a: f32) {
        let pl = panel_layout(self.size);
        let r = pl.panel;
        // Soft shadow, then the card.
        p.rect(r.grow(6.0), 18.0, black(0.18 * a));
        p.rect(r, 14.0, rgba(0x17181c, 0.96 * a));
        p.text(r.x + PANEL_PAD, r.y + PANEL_PAD + 14.0, "Sozlamalar", 15.0, white(0.96 * a));
        let rows = panel_rows();
        let sel = selected(s);
        for (ri, ((title, opts), rects)) in rows.iter().zip(&pl.rows).enumerate() {
            let ty = rects[0].y - 8.0;
            p.text(r.x + PANEL_PAD, ty, title, 12.0, white(0.55 * a));
            let track = Rect::new(rects[0].x, rects[0].y, rects.last().map_or(0.0, |l| l.x + l.w) - rects[0].x, 30.0);
            p.rect(track, 9.0, white(0.07 * a));
            for (i, (label, rect)) in opts.iter().zip(rects).enumerate() {
                let on = sel[ri] == Some(i);
                let hot = self.hover == Hit::Choice(ri as u8, i as u8);
                let cell = rect.grow(-2.0);
                if on {
                    p.rect(cell, 7.0, accent(a));
                } else if hot {
                    p.rect(cell, 7.0, white(0.1 * a));
                }
                let tw = p.measure(label, 13.0);
                let (cx, cy) = cell.center();
                p.text(cx - tw / 2.0, cy + 4.5, label, 13.0, white(if on { a } else { 0.82 * a }));
            }
        }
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

fn paint_caption(p: &mut Painter, text: &str, w: f32, h: f32, lift: f32) {
    let size = (h * 0.042).clamp(16.0, 46.0);
    let line_h = size * 1.32;
    let lines = wrap(p, text, size, w * 0.86);
    let mut y = h - (h * 0.055).max(18.0) - lift - line_h * lines.len() as f32;
    for line in &lines {
        let tw = p.measure(line, size);
        let pad = size * 0.32;
        let bg = Rect::new((w - tw) / 2.0 - pad, y, tw + 2.0 * pad, line_h);
        p.rect(bg, size * 0.18, black(0.62));
        p.text((w - tw) / 2.0, y + line_h * 0.76, line, size, white(0.97));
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
            let tw = p.measure(s, 16.0);
            let b = Rect::new(cx - tw / 2.0 - 18.0, h * 0.18, tw + 36.0, 38.0);
            p.rect(b, 19.0, rgba(0x15161a, 0.82 * a));
            p.text(b.x + 18.0, b.y + 25.0, s, 16.0, white(a));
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
        o.settings_open = true;
        let pl = panel_layout(o.size);
        let (x, y) = pl.rows[2][1].center();
        assert_eq!(o.hit(x, y), Hit::Choice(2, 1));
        assert_eq!(o.hit(pl.panel.x + 5.0, pl.panel.y + 5.0), Hit::Panel);
        let l = layout(o.size);
        let (x, y) = l.gear.center();
        assert_eq!(o.hit(x, y), Hit::Gear);
        // Panel fits inside the window even when small.
        let small = panel_layout((360.0, 640.0));
        assert!(small.panel.x >= 0.0 && small.panel.x + small.panel.w <= 360.0);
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
