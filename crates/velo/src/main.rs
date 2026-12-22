//! velo — a pure-Rust video player.

mod clock;
mod library;
mod mpris;
mod osd;
mod pipeline;
mod settings;
mod subs;
mod portal;
mod welcome;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use velo_core::{Micros, VideoFrame};
use velo_render::Renderer;
use velo_render::ui::Painter;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::platform::wayland::WindowAttributesExtWayland;
use winit::window::{CursorIcon, Fullscreen, ResizeDirection, Window, WindowId};

use clock::Clock;
use osd::{Flash, Hit, Osd, View};
use pipeline::{Output, Pipeline};
use settings::{LONG_STEPS, SHORT_STEPS, SeekMode, Settings, VOLUME_STEPS};

/// A seek may take this long before Auto mode lands on a keyframe instead.
const SEEK_BUDGET_MS: f64 = 350.0;
/// Speeds that [ and ] step through.
const SPEEDS: [f64; 9] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0, 3.0];
const DOUBLE_CLICK: Duration = Duration::from_millis(350);
const SCRUB_EVERY: Duration = Duration::from_millis(90);
/// Pointer travel (logical px) that turns a press on the video into a window move.
const DRAG_SLOP: f32 = 5.0;
/// Width of the invisible resize border of the undecorated window.
const EDGE: f32 = 6.0;

/// A left-button press that has not been released yet.
struct Press {
    hit: Hit,
    at: (f32, f32),
}

/// Wakes the UI: the decoder has frames, or a media-key/D-Bus command came in.
enum Wake {
    Frames,
    Mpris(mpris::Cmd),
    /// Files picked in the "open" dialog; `true` = each in a new window.
    Opened(Vec<PathBuf>, bool),
}

struct Player {
    path: PathBuf,
    mode: velo_video::Mode,
    proxy: EventLoopProxy<Wake>,
    window: Option<Arc<Window>>,
    renderer: Option<Renderer>,
    pipeline: Option<Pipeline>,
    clock: Clock,
    generation: u64,
    /// Next frame to show, already received from the decoder.
    next: Option<VideoFrame>,
    /// While seeking, frames before this are decoded but not shown.
    seek_target: Option<Micros>,
    started: bool,
    ended: bool,
    last_click: Option<Instant>,
    error: Option<String>,
    osd: Osd,
    painter: Painter,
    press: Option<Press>,
    /// Release of the second click of a double-click does nothing.
    swallow_release: bool,
    last_scrub: Instant,
    /// Timestamp of the picture on screen.
    shown_pts: Micros,
    pointer_hidden: bool,
    title: String,
    subtitle: String,
    /// When the current seek was asked for, and whether the one before it was
    /// so recent that the user is holding a key or dragging.
    seek_started: Option<Instant>,
    rapid_seek: bool,
    previewed: bool,
    settings: Settings,
    modifiers: ModifiersState,
    /// Learned cost of exact seeks: milliseconds per second decoded from the
    /// keyframe to the target.
    seek_cost: Option<f64>,
    /// Decode distance (keyframe to target) of the pending seek.
    seek_distance: Micros,
    mpris: Option<mpris::Mpris>,
    mpris_at: Instant,
    url: String,
    positions: library::Positions,
    recent: library::Recent,
    /// Start screen, while no video is open.
    welcome: Option<welcome::Welcome>,
    /// Videos in the current file's folder, and where we are in it.
    playlist: Vec<PathBuf>,
    playlist_at: Option<usize>,
    subs: Option<subs::Subtitles>,
    subs_on: bool,
    /// Frames shown / skipped as late since the last report (VELO_STATS=1).
    stats: Option<(u32, u32, Instant)>,
}

impl Player {
    fn window(&self) -> &Window {
        self.window.as_ref().expect("window exists while running")
    }

    fn seek_to(&mut self, to: Micros) {
        let to = match self.pipeline.as_ref().and_then(|p| p.info.duration) {
            Some(d) => to.clamp(0, (d - 1).max(0)),
            None => to.max(0),
        };
        if let Some(p) = &self.pipeline {
            p.seek(to);
        }
        // The decode thread numbers seeks the same way, so frames from before
        // this seek are recognised and dropped without waiting for a reply.
        self.generation += 1;
        self.next = None;
        let now = Instant::now();
        self.rapid_seek = self.seek_started.is_some_and(|t| now - t < Duration::from_millis(400));
        self.seek_started = Some(now);
        self.previewed = false;
        self.seek_distance = to - self.keyframe_before(to).unwrap_or(to);
        self.seek_target = Some(to);
        self.ended = false;
        self.clock.reset_to(to);
        if let Some(m) = &self.mpris {
            m.seeked(to);
        }
    }

    /// Takes what the decoder has produced and decides what to show.
    /// Returns when the UI should wake up next on its own.
    fn pump(&mut self) -> Option<Instant> {
        let Some(pipeline) = &self.pipeline else { return None };
        loop {
            if self.next.is_none() {
                match pipeline.frames.try_recv() {
                    Ok(Output::Frame { generation, frame }) if generation == self.generation => {
                        if let Some(target) = self.seek_target {
                            // Accurate seek: decode from the keyframe, show from the target.
                            // A frame lasting past the target still counts.
                            if frame.pts + 40_000 <= target {
                                // While seeks come in quick succession (key held,
                                // scrubbing) show the keyframe at once, so the
                                // picture follows the input without waiting.
                                if self.rapid_seek && !self.previewed {
                                    self.previewed = true;
                                    if let Some(r) = &mut self.renderer {
                                        r.upload(&frame);
                                    }
                                    self.window().request_redraw();
                                }
                                continue;
                            }
                        }
                        self.next = Some(frame);
                    }
                    Ok(Output::Frame { .. }) => continue,
                    Ok(Output::End { generation }) if generation == self.generation => {
                        self.ended = true;
                        break;
                    }
                    Ok(Output::End { .. }) => continue,
                    Ok(Output::Decoder(_)) => {
                        self.subtitle = self.subtitle.replace("GPU", "CPU");
                        continue;
                    }
                    Ok(Output::Error(e)) => {
                        log::error!("{e}");
                        if self.started {
                            // Playing already: say so and carry on.
                            self.osd.flash(Flash::Text(format!("Xato: {e}")));
                            self.window().request_redraw();
                            continue;
                        }
                        // Nothing to show: go back to the start screen and explain.
                        let name = self.title.clone();
                        self.show_welcome(Some(format!("{name} ochilmadi: {e}")));
                        if let Some(w) = &self.window {
                            w.request_redraw();
                        }
                        return None;
                    }
                    Err(_) => break,
                }
            }
            let Some(frame) = &self.next else { break };

            if !self.started {
                // The clock starts with the first picture, so nothing is skipped
                // while the decoder warms up.
                self.started = true;
                self.clock.set(frame.pts);
                self.clock.resume();
            }
            let seeking = self.seek_target.is_some();
            let now = self.clock.now();
            if frame.pts > now && !seeking {
                break;
            }
            // Due (or the first frame after a seek, shown even when paused).
            let frame = self.next.take().expect("checked above");
            if seeking {
                self.seek_target = None;
                self.clock.set(frame.pts);
                if let Some(t) = self.seek_started {
                    let ms = t.elapsed().as_secs_f64() * 1e3;
                    log::debug!("seek shown after {ms:.0} ms");
                    // Learn how fast this file decodes, from seeks that had to
                    // decode a while (and were not cut short by the next one).
                    if self.seek_distance > 300_000 && !self.rapid_seek {
                        let per_sec = ms / (self.seek_distance as f64 / 1e6);
                        self.seek_cost = Some(self.seek_cost.map_or(per_sec, |c| c * 0.6 + per_sec * 0.4));
                    }
                }
            }
            // If the following frame is due too, this one is late: skip it.
            if !seeking
                && let Ok(Output::Frame { generation, frame: after }) = pipeline.frames.try_recv()
            {
                if generation == self.generation {
                    self.next = Some(after);
                    if self.next.as_ref().is_some_and(|n| n.pts <= now) {
                        if let Some(s) = &mut self.stats {
                            s.1 += 1;
                        }
                        continue;
                    }
                }
            }
            self.shown_pts = frame.pts;
            if let Some(s) = &mut self.stats {
                s.0 += 1;
                if s.2.elapsed() >= Duration::from_secs(5) {
                    log::info!("stats: {:.1} fps shown, {} late frames skipped", s.0 as f64 / s.2.elapsed().as_secs_f64(), s.1);
                    *s = (0, 0, Instant::now());
                }
            }
            if let Some(r) = &mut self.renderer {
                r.upload(&frame);
            }
            self.window().request_redraw();
            if seeking {
                break;
            }
        }

        if self.clock.paused() || self.ended {
            return None;
        }
        let pts = self.next.as_ref()?.pts;
        Some(self.clock.instant_of(pts))
    }

    fn toggle_fullscreen(&self) {
        let w = self.window();
        w.set_fullscreen(if w.fullscreen().is_some() { None } else { Some(Fullscreen::Borderless(None)) });
    }

    fn duration(&self) -> Option<Micros> {
        self.pipeline.as_ref().and_then(|p| p.info.duration)
    }

    fn toggle_pause(&mut self) {
        if self.ended {
            self.seek_to(0);
            self.clock.resume();
        } else {
            self.clock.toggle();
        }
        self.osd.flash(if self.clock.paused() { Flash::Pause } else { Flash::Play });
    }

    /// Starts playing `path` in the existing window (or before it exists).
    /// The previous file's position is remembered first.
    fn start_file(&mut self, path: PathBuf) -> Result<(), String> {
        self.remember_position();
        // Stop the old decoder and sound before opening the new ones.
        self.pipeline = None;
        let muted = self.clock.muted();
        let volume = if self.window.is_some() { self.clock.volume() } else { self.settings.volume };
        let speed = self.clock.speed();
        self.clock = Clock::new();
        self.clock.set_speed(speed);

        let proxy = self.proxy.clone();
        let mut audio_out = None;
        let open_audio = |a: &velo_core::StreamInfo| match velo_audio::AudioOutput::open(a.sample_rate) {
            Ok(o) => {
                let sink = o.sink();
                audio_out = Some(o);
                Some(sink)
            }
            Err(e) => {
                log::warn!("no sound: {e}");
                None
            }
        };
        let pipeline = Pipeline::start(path.clone(), self.mode, open_audio, move || {
            let _ = proxy.send_event(Wake::Frames);
        })?;
        if let Some(o) = audio_out {
            self.clock.attach_audio(o);
        }
        self.clock.set_volume(volume);
        if muted {
            self.clock.toggle_mute();
        }

        self.path = path;
        self.generation = 0;
        self.next = None;
        self.seek_target = None;
        self.started = false;
        self.ended = false;
        self.shown_pts = 0;
        self.seek_cost = None;
        self.seek_started = None;
        self.rapid_seek = false;
        self.error = None;
        self.subs = subs::Subtitles::find_for(&self.path).and_then(|p| subs::Subtitles::load(&p));
        if let Some(s) = &self.subs {
            log::info!("subtitles: {} ({} cues)", s.name, s.len());
        }
        self.playlist = library::folder(&self.path);
        self.playlist_at = library::index_of(&self.playlist, &self.path);

        let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let v = &pipeline.info.video;
        let engine = if pipeline.info.decoder.contains("vaapi") { "GPU" } else { "CPU" };
        let mut sub = format!("{}\u{00d7}{}  \u{00b7}  {}  \u{00b7}  {engine}", v.width, v.height, v.codec);
        if let (Some(i), n) = (self.playlist_at, self.playlist.len())
            && n > 1
        {
            sub.push_str(&format!("  \u{00b7}  {} / {n}", i + 1));
        }
        self.subtitle = sub;
        self.title = name.clone();
        self.url = std::fs::canonicalize(&self.path).map(|p| format!("file://{}", p.display())).unwrap_or_default();
        if let Some(w) = &self.window {
            w.set_title(&format!("{name} \u{2014} velo"));
        }
        self.pipeline = Some(pipeline);
        self.welcome = None;
        self.recent.touch(&self.path);
        if self.window.is_some() {
            self.resume_position();
            self.publish(true);
        }
        Ok(())
    }

    /// Opens `path` here; on failure shows the start screen with the reason.
    fn open_here(&mut self, path: PathBuf) {
        self.remember_position();
        if let Err(e) = self.start_file(path.clone()) {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            log::warn!("{}: {e}", path.display());
            self.show_welcome(Some(format!("{name} ochilmadi: {e}")));
        }
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }

    fn show_welcome(&mut self, error: Option<String>) {
        self.pipeline = None;
        self.title.clear();
        self.subtitle.clear();
        let recent = self
            .recent
            .existing(6)
            .into_iter()
            .map(|path| welcome::Entry { resume: self.positions.get(&path), path })
            .collect();
        self.welcome = Some(welcome::Welcome { recent, error, ..Default::default() });
        if let Some(w) = &self.window {
            w.set_title("Velo");
            w.set_cursor_visible(true);
        }
    }

    /// Shows the system file chooser; the answer arrives as `Wake::Opened`.
    fn pick_files(&mut self, new_windows: bool) {
        if let Some(w) = &mut self.welcome {
            if w.picking {
                return;
            }
            w.picking = true;
        }
        let proxy = self.proxy.clone();
        portal::pick_videos(move |files| drop(proxy.send_event(Wake::Opened(files, new_windows))));
    }

    fn on_opened(&mut self, files: Vec<PathBuf>, new_windows: bool) {
        if let Some(w) = &mut self.welcome {
            w.picking = false;
        }
        let (subs, videos): (Vec<_>, Vec<_>) = files
            .into_iter()
            .partition(|p| p.extension().and_then(|e| e.to_str()).is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "srt" | "vtt")));
        if let Some(sub) = subs.first()
            && self.pipeline.is_some()
        {
            self.load_subtitles(sub);
        }
        let mut videos = videos.into_iter();
        let here = if new_windows && self.pipeline.is_some() { None } else { videos.next() };
        for extra in videos {
            spawn_window(Some(&extra));
        }
        if let Some(p) = here {
            self.open_here(p);
        }
    }

    fn load_subtitles(&mut self, path: &std::path::Path) {
        match subs::Subtitles::load(path) {
            Some(s) => {
                self.osd.flash(Flash::Text(format!("Subtitr: {}", s.name)));
                self.subs = Some(s);
                self.subs_on = true;
            }
            None => self.osd.flash(Flash::Text("Subtitr o\u{2018}qilmadi".into())),
        }
    }

    fn remember_position(&mut self) {
        if self.pipeline.is_some() && self.started {
            let d = self.duration();
            let pos = if self.ended { d.unwrap_or(0) } else { self.shown_pts };
            self.positions.set(&self.path.clone(), pos, d);
            self.positions.save();
        }
    }

    fn resume_position(&mut self) {
        if let Some(t) = self.positions.get(&self.path) {
            self.seek_to(t);
            self.osd.flash(Flash::Text(format!("Davom ettirilmoqda  {}", osd::format_time(t))));
            self.osd.poke();
        }
    }

    /// Plays the next (`1`) or previous (`-1`) video of the folder.
    fn step_playlist(&mut self, dir: isize) -> bool {
        let (Some(i), n) = (self.playlist_at, self.playlist.len()) else { return false };
        let j = i as isize + dir;
        if j < 0 || j >= n as isize {
            self.osd.flash(Flash::Text(if dir > 0 { "Oxirgi video".into() } else { "Birinchi video".into() }));
            return false;
        }
        let next = self.playlist[j as usize].clone();
        match self.start_file(next) {
            Ok(()) => true,
            Err(e) => {
                self.osd.flash(Flash::Text(format!("Ochilmadi: {e}")));
                false
            }
        }
    }

    fn keyframes(&self) -> &[Micros] {
        self.pipeline.as_ref().map_or(&[], |p| &p.info.keyframes)
    }

    fn keyframe_before(&self, t: Micros) -> Option<Micros> {
        let k = self.keyframes();
        let i = k.partition_point(|&x| x <= t);
        (i > 0).then(|| k[i - 1])
    }

    fn keyframe_after(&self, t: Micros) -> Option<Micros> {
        let k = self.keyframes();
        k.get(k.partition_point(|&x| x < t)).copied()
    }

    /// Expected milliseconds for an exact seek to `t`.
    fn seek_cost_ms(&self, t: Micros) -> f64 {
        let Some(k) = self.keyframe_before(t) else { return 0.0 };
        let per_sec = self.seek_cost.unwrap_or_else(|| {
            // Before anything is learned: scale by picture size (4K about
            // 200 ms per second of video on an integrated GPU).
            let v = self.pipeline.as_ref().map(|p| (p.info.video.width * p.info.video.height) as f64);
            v.map_or(50.0, |px| (px / 8.3e6 * 200.0).max(30.0))
        });
        (t - k) as f64 / 1e6 * per_sec
    }

    /// Where a seek from `base` toward `target` should land under the
    /// current seek mode: the exact time, or a keyframe in the same direction.
    fn landing(&self, base: Micros, target: Micros) -> Micros {
        let snap = match self.settings.seek_mode {
            SeekMode::Precise => false,
            SeekMode::Fast => true,
            SeekMode::Auto => self.seek_cost_ms(target) > SEEK_BUDGET_MS,
        };
        if !snap {
            return target;
        }
        let k = if target >= base { self.keyframe_after(target) } else { self.keyframe_before(target) };
        // Never let snapping reverse the direction or overshoot the end.
        match k {
            Some(k) if (target >= base && k > base) || (target < base && k < base) => k,
            _ => target,
        }
    }

    fn seek_by(&mut self, d: Micros) {
        let base = if self.seek_target.is_some() { self.seek_target.unwrap_or(self.shown_pts) } else { self.clock.now() };
        let to = self.landing(base, base + d);
        self.seek_to(to);
        let moved = (to - base) as f64 / 1e6;
        let text = if moved >= 0.0 { format!("+{:.0} s", moved) } else { format!("\u{2212}{:.0} s", -moved) };
        self.osd.flash(Flash::Text(text));
        self.osd.poke();
    }

    fn set_speed(&mut self, speed: f64) {
        let pos = self.shown_pts;
        self.clock.set_speed(speed);
        // Buffered sound was stretched for the old speed: refill from here.
        if self.pipeline.is_some() {
            self.seek_to(pos);
        }
        self.osd.flash(Flash::Text(format!("Tezlik {}", osd::format_speed(speed))));
        self.osd.poke();
    }

    fn step_speed(&mut self, dir: i32) {
        let cur = self.clock.speed();
        let next = if dir > 0 {
            SPEEDS.iter().copied().find(|&s| s > cur + 1e-3).unwrap_or(cur)
        } else {
            SPEEDS.iter().rev().copied().find(|&s| s < cur - 1e-3).unwrap_or(cur)
        };
        if (next - cur).abs() > 1e-3 {
            self.set_speed(next);
        } else {
            self.osd.flash(Flash::Text(format!("Tezlik {}", osd::format_speed(cur))));
        }
    }

    fn seek_short(&self) -> Micros {
        self.settings.seek_short as Micros * 1_000_000
    }

    fn seek_long(&self) -> Micros {
        self.settings.seek_long as Micros * 1_000_000
    }

    fn choose(&mut self, row: u8, i: u8) {
        let i = i as usize;
        let s = &mut self.settings;
        match row {
            0 => s.seek_short = SHORT_STEPS[i.min(SHORT_STEPS.len() - 1)],
            1 => s.seek_long = LONG_STEPS[i.min(LONG_STEPS.len() - 1)],
            2 => s.seek_mode = SeekMode::ALL[i.min(SeekMode::ALL.len() - 1)],
            _ => s.volume_step = VOLUME_STEPS[i.min(VOLUME_STEPS.len() - 1)],
        }
        self.settings.save();
    }

    fn volume_step(&self) -> f32 {
        self.settings.volume_step as f32 / 100.0
    }

    fn volume_by(&mut self, d: f32) {
        let v = self.clock.change_volume(d);
        self.osd.flash(Flash::Text(format!("Ovoz {:.0}%", v * 100.0)));
    }

    fn toggle_mute(&mut self) {
        let m = self.clock.toggle_mute();
        let v = self.clock.volume();
        self.osd.flash(Flash::Text(if m { "Ovoz o\u{2018}chirildi".into() } else { format!("Ovoz {:.0}%", v * 100.0) }));
    }

    fn scrub(&mut self, x: f32, force: bool) {
        let Some(d) = self.duration() else { return };
        let now = Instant::now();
        if !force && now - self.last_scrub < SCRUB_EVERY {
            return;
        }
        self.last_scrub = now;
        let t = (d as f64 * self.osd.seek_fraction(x) as f64) as Micros;
        self.seek_to(t);
        self.shown_pts = t;
    }

    fn logical_size(&self) -> (f32, f32) {
        let w = self.window();
        let s = w.inner_size().to_logical::<f32>(w.scale_factor());
        (s.width, s.height)
    }

    /// Edge of the undecorated window under the pointer, for resizing.
    fn edge_at(&self, (x, y): (f32, f32)) -> Option<ResizeDirection> {
        if self.window().fullscreen().is_some() {
            return None;
        }
        let (w, h) = self.logical_size();
        let (l, r, t, b) = (x < EDGE, x > w - EDGE, y < EDGE, y > h - EDGE);
        Some(match (l, r, t, b) {
            (true, _, true, _) => ResizeDirection::NorthWest,
            (_, true, true, _) => ResizeDirection::NorthEast,
            (true, _, _, true) => ResizeDirection::SouthWest,
            (_, true, _, true) => ResizeDirection::SouthEast,
            (true, ..) => ResizeDirection::West,
            (_, true, ..) => ResizeDirection::East,
            (_, _, true, _) => ResizeDirection::North,
            (_, _, _, true) => ResizeDirection::South,
            _ => return None,
        })
    }

    fn on_key(&mut self, event_loop: &ActiveEventLoop, key: &Key) {
        let ctrl = self.modifiers.control_key();
        if let Key::Character(c) = key
            && ctrl
        {
            match c.to_lowercase().as_str() {
                "o" => self.pick_files(self.modifiers.shift_key()),
                "n" => spawn_window(None),
                "w" | "q" => event_loop.exit(),
                _ => {}
            }
            return;
        }
        if self.welcome.is_some() {
            match key {
                Key::Named(NamedKey::Escape) if self.window().fullscreen().is_some() => {
                    self.window().set_fullscreen(None)
                }
                Key::Named(NamedKey::Escape) => event_loop.exit(),
                Key::Named(NamedKey::Enter) => {
                    let first = self.welcome.as_ref().and_then(|w| w.recent.first()).map(|e| e.path.clone());
                    match first {
                        Some(p) => self.open_here(p),
                        None => self.pick_files(false),
                    }
                }
                Key::Character(c) if c.as_str() == "o" || c.as_str() == "O" => self.pick_files(false),
                Key::Character(c) if c.as_str() == "q" || c.as_str() == "Q" => event_loop.exit(),
                Key::Character(c) if c.as_str() == "f" || c.as_str() == "F" => self.toggle_fullscreen(),
                _ => {}
            }
            return;
        }
        match key {
            Key::Named(NamedKey::Space) => self.toggle_pause(),
            Key::Named(NamedKey::ArrowRight) if self.modifiers.shift_key() => self.seek_by(self.seek_long()),
            Key::Named(NamedKey::ArrowLeft) if self.modifiers.shift_key() => self.seek_by(-self.seek_long()),
            Key::Named(NamedKey::ArrowRight) => self.seek_by(self.seek_short()),
            Key::Named(NamedKey::ArrowLeft) => self.seek_by(-self.seek_short()),
            Key::Named(NamedKey::PageDown) => {
                self.step_playlist(1);
            }
            Key::Named(NamedKey::PageUp) => {
                self.step_playlist(-1);
            }
            Key::Named(NamedKey::Home) => {
                self.seek_to(0);
                self.osd.poke();
            }
            Key::Named(NamedKey::ArrowUp) => self.volume_by(self.volume_step()),
            Key::Named(NamedKey::ArrowDown) => self.volume_by(-self.volume_step()),
            Key::Named(NamedKey::Escape) if self.osd.settings_open => self.osd.settings_open = false,
            Key::Named(NamedKey::Escape) if self.window().fullscreen().is_some() => {
                self.window().set_fullscreen(None)
            }
            Key::Named(NamedKey::Escape) => event_loop.exit(),
            Key::Character(c) => match c.as_str() {
                "f" | "F" => self.toggle_fullscreen(),
                "m" | "M" => self.toggle_mute(),
                "q" | "Q" => event_loop.exit(),
                "l" | "L" => self.seek_by(self.seek_long()),
                "j" | "J" => self.seek_by(-self.seek_long()),
                "s" | "S" => self.osd.settings_open = !self.osd.settings_open,
                "v" | "V" => {
                    let text = if self.subs.is_none() {
                        "Subtitr yo\u{2018}q".to_string()
                    } else {
                        self.subs_on = !self.subs_on;
                        if self.subs_on { "Subtitr yoqildi".into() } else { "Subtitr o\u{2018}chirildi".into() }
                    };
                    self.osd.flash(Flash::Text(text));
                }
                "n" | "N" => {
                    self.step_playlist(1);
                }
                "p" | "P" => {
                    self.step_playlist(-1);
                }
                "k" | "K" => self.toggle_pause(),
                "]" | "}" => self.step_speed(1),
                "[" | "{" => self.step_speed(-1),
                "\\" | "|" => self.set_speed(1.0),
                d if d.len() == 1 && d.as_bytes()[0].is_ascii_digit() => {
                    // 0..9 jump to 0 %..90 %.
                    if let Some(total) = self.duration() {
                        let pct = (d.as_bytes()[0] - b'0') as i64;
                        let base = self.shown_pts;
                        let to = self.landing(base, total * pct / 10);
                        self.seek_to(to);
                        self.osd.poke();
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn on_pointer_move(&mut self, x: f32, y: f32) {
        self.osd.pointer = Some((x, y));
        if self.welcome.is_some() {
            let size = self.logical_size();
            let edge = self.edge_at((x, y));
            let w = self.welcome.as_mut().expect("checked");
            let hit = w.hit(x, y, size);
            w.hover = Some(hit);
            let icon = match (edge, hit) {
                (Some(d), _) => CursorIcon::from(d),
                (None, welcome::Hit::Open | welcome::Hit::Recent(_) | welcome::Hit::Close) => CursorIcon::Pointer,
                _ => CursorIcon::Default,
            };
            self.window().set_cursor(icon);
            return;
        }
        self.osd.poke();
        if self.osd.scrubbing {
            self.scrub(x, false);
            return;
        }
        if self.osd.adjusting_volume {
            let f = self.osd.volume_fraction(x);
            self.clock.set_volume(f);
            return;
        }
        if let Some(p) = &self.press
            && matches!(p.hit, Hit::Video | Hit::TopBar)
            && ((x - p.at.0).powi(2) + (y - p.at.1).powi(2)).sqrt() > DRAG_SLOP
            && self.window().fullscreen().is_none()
        {
            self.press = None;
            self.last_click = None;
            let _ = self.window().drag_window();
            return;
        }
        self.osd.hover = self.osd.hit(x, y);
        let icon = match self.edge_at((x, y)) {
            Some(d) => CursorIcon::from(d),
            None if matches!(self.osd.hover, Hit::Video | Hit::TopBar | Hit::None) => CursorIcon::Default,
            None => CursorIcon::Pointer,
        };
        self.window().set_cursor(icon);
    }

    fn on_press(&mut self, event_loop: &ActiveEventLoop) {
        let Some((x, y)) = self.osd.pointer else { return };
        if let Some(d) = self.edge_at((x, y)) {
            let _ = self.window().drag_resize_window(d);
            return;
        }
        if let Some(w) = &self.welcome {
            match w.hit(x, y, self.logical_size()) {
                welcome::Hit::Open => self.pick_files(false),
                welcome::Hit::Recent(i) => {
                    let path = w.recent.get(i).map(|e| e.path.clone());
                    if let Some(p) = path {
                        self.open_here(p);
                    }
                }
                welcome::Hit::Close => event_loop.exit(),
                welcome::Hit::Background | welcome::Hit::None => {
                    let _ = self.window().drag_window();
                }
            }
            return;
        }
        let hit = self.osd.hit(x, y);
        self.osd.poke();
        if self.osd.settings_open && matches!(hit, Hit::Video | Hit::TopBar | Hit::None) {
            // A click outside the open panel just closes it.
            self.osd.settings_open = false;
            return;
        }
        match hit {
            Hit::Seek => {
                self.osd.scrubbing = true;
                self.scrub(x, true);
            }
            Hit::Volume => {
                self.osd.adjusting_volume = true;
                let f = self.osd.volume_fraction(x);
                self.clock.set_volume(f);
            }
            Hit::Play => self.toggle_pause(),
            Hit::Back => self.seek_by(-self.seek_short()),
            Hit::Forward => self.seek_by(self.seek_short()),
            Hit::Gear => self.osd.settings_open = !self.osd.settings_open,
            Hit::Choice(r, i) => self.choose(r, i),
            Hit::Panel => {}
            Hit::Mute => self.toggle_mute(),
            Hit::Fullscreen => self.toggle_fullscreen(),
            Hit::Close => event_loop.exit(),
            Hit::Video | Hit::TopBar => {
                let now = Instant::now();
                if self.last_click.is_some_and(|t| now - t < DOUBLE_CLICK) {
                    // Double click: fullscreen, and undo the pause the first click made.
                    self.last_click = None;
                    self.swallow_release = true;
                    self.toggle_fullscreen();
                    if hit == Hit::Video {
                        self.clock.toggle();
                    }
                } else {
                    self.last_click = Some(now);
                    self.press = Some(Press { hit, at: (x, y) });
                }
            }
            Hit::None => {}
        }
    }

    fn on_release(&mut self) {
        if self.osd.scrubbing {
            self.osd.scrubbing = false;
            if let Some((x, _)) = self.osd.pointer {
                self.scrub(x, true);
            }
        }
        self.osd.adjusting_volume = false;
        if std::mem::take(&mut self.swallow_release) {
            return;
        }
        if let Some(p) = self.press.take()
            && p.hit == Hit::Video
        {
            self.toggle_pause();
        }
    }

    fn paint_overlay(&mut self) {
        let window = self.window.clone().expect("window exists");
        let (size, fullscreen) = (self.logical_size(), window.fullscreen().is_some());
        self.painter.clear();
        self.painter.scale = window.scale_factor() as f32;
        if let Some(w) = &self.welcome {
            w.paint(&mut self.painter, size);
            return;
        }
        let view = View {
            size,
            position: self.shown_pts,
            duration: self.duration(),
            paused: self.clock.paused() || self.ended,
            volume: self.clock.volume(),
            muted: self.clock.muted(),
            fullscreen,
            title: &self.title,
            subtitle: &self.subtitle,
            settings: &self.settings,
            speed: self.clock.speed(),
            caption: if self.subs_on { self.subs.as_ref().and_then(|s| s.at(self.shown_pts)) } else { None },
        };
        self.osd.paint(&mut self.painter, &view);
    }
}

impl ApplicationHandler<Wake> for Player {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let path = self.path.clone();
        let mut failed = None;
        if !path.as_os_str().is_empty()
            && let Err(e) = self.start_file(path.clone())
        {
            eprintln!("velo: {}: {e}", path.display());
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            failed = Some(format!("{name} ochilmadi: {e}"));
        }
        // Fit the video into 80 % of the screen, keeping its aspect ratio.
        let (mut w, mut h) = match &self.pipeline {
            Some(p) => (p.info.video.width.max(320) as f64, p.info.video.height.max(180) as f64),
            None => (960.0, 600.0),
        };
        if let Some(m) = event_loop.primary_monitor().or_else(|| event_loop.available_monitors().next()) {
            let s = m.size().to_logical::<f64>(m.scale_factor());
            let k = (s.width * 0.8 / w).min(s.height * 0.8 / h).min(1.0);
            (w, h) = (w * k, h * k);
        }
        let title = if self.pipeline.is_some() { format!("{} \u{2014} velo", self.title) } else { "Velo".into() };
        let attrs = Window::default_attributes()
            .with_title(title)
            .with_decorations(false)
            .with_name("velo", "velo")
            .with_transparent(false)
            .with_inner_size(LogicalSize::new(w, h))
            .with_min_inner_size(LogicalSize::new(240.0, 135.0));
        let window = match event_loop.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(e) => {
                eprintln!("velo: window: {e}");
                event_loop.exit();
                return;
            }
        };
        let size = window.inner_size();
        match Renderer::new(event_loop.owned_display_handle(), window.clone(), size.width, size.height) {
            Ok(r) => {
                if let Some(p) = &self.pipeline {
                    let audio = p
                        .info
                        .audio
                        .as_ref()
                        .map(|a| format!("{} {} Hz {} ch", a.codec, a.sample_rate, a.channels))
                        .unwrap_or_else(|| "no audio".into());
                    log::info!(
                        "{}: {}x{} {} via {}, {}, GPU {}",
                        self.title,
                        p.info.video.width,
                        p.info.video.height,
                        p.info.video.codec,
                        p.info.decoder,
                        audio,
                        r.adapter_name()
                    );
                }
                if r.supports_dmabuf() && std::env::var_os("VELO_NO_ZERO_COPY").is_none() {
                    velo_core::ZERO_COPY.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                self.renderer = Some(r);
            }
            Err(e) => {
                eprintln!("velo: GPU: {e}");
                event_loop.exit();
                return;
            }
        }
        let proxy = self.proxy.clone();
        let initial = mpris::State {
            title: self.title.clone(),
            url: self.url.clone(),
            length: self.pipeline.as_ref().and_then(|p| p.info.duration).unwrap_or(0),
            volume: self.settings.volume as f64,
            ..Default::default()
        };
        self.mpris = mpris::Mpris::start(move |c| drop(proxy.send_event(Wake::Mpris(c))), initial);
        self.window = Some(window);
        if self.pipeline.is_some() {
            self.resume_position();
        } else {
            self.show_welcome(failed);
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, w: Wake) {
        match w {
            Wake::Mpris(cmd) => {
                self.on_mpris(event_loop, cmd);
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
            Wake::Opened(files, new_windows) => {
                self.on_opened(files, new_windows);
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
            Wake::Frames => {}
        }
        self.schedule(event_loop);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(s) => {
                if let Some(r) = &mut self.renderer {
                    r.resize(s.width, s.height);
                }
                self.window().request_redraw();
            }
            WindowEvent::ScaleFactorChanged { .. } => self.window().request_redraw(),
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::DroppedFile(path)
                if path.extension().and_then(|e| e.to_str()).is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "srt" | "vtt")) =>
            {
                self.load_subtitles(&path);
                self.window().request_redraw();
            }
            WindowEvent::DroppedFile(path) => self.open_here(path),
            WindowEvent::RedrawRequested => {
                self.paint_overlay();
                let window = self.window.clone().expect("window exists");
                if let Some(r) = &mut self.renderer
                    && !r.draw(&mut self.painter, || window.pre_present_notify())
                {
                    window.request_redraw();
                }
            }
            WindowEvent::KeyboardInput { event: KeyEvent { logical_key, state: ElementState::Pressed, .. }, .. } => {
                self.on_key(event_loop, &logical_key);
                self.window().request_redraw();
            }
            WindowEvent::CursorMoved { position, .. } => {
                let p = position.to_logical::<f32>(self.window().scale_factor());
                self.on_pointer_move(p.x, p.y);
                self.window().request_redraw();
            }
            WindowEvent::CursorLeft { .. } => {
                self.osd.pointer = None;
                self.osd.hover = Hit::None;
                self.window().request_redraw();
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                match state {
                    ElementState::Pressed => self.on_press(event_loop),
                    ElementState::Released => self.on_release(),
                }
                self.window().request_redraw();
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Right, .. } => {
                self.toggle_pause();
                self.window().request_redraw();
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let steps = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(p) => (p.y / 40.0) as f32,
                };
                if steps != 0.0 {
                    self.volume_by(self.volume_step() * steps.clamp(-3.0, 3.0));
                    self.window().request_redraw();
                }
            }
            _ => {}
        }
        self.schedule(event_loop);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.schedule(event_loop);
    }
}

impl Player {
    fn on_mpris(&mut self, event_loop: &ActiveEventLoop, cmd: mpris::Cmd) {
        use mpris::Cmd;
        match cmd {
            Cmd::PlayPause => self.toggle_pause(),
            Cmd::Play if self.clock.paused() || self.ended => self.toggle_pause(),
            Cmd::Pause if !self.clock.paused() => self.toggle_pause(),
            Cmd::Play | Cmd::Pause => {}
            Cmd::Stop => {
                self.clock.pause();
                self.seek_to(0);
            }
            Cmd::Seek(d) => {
                let t = self.shown_pts;
                self.seek_to(t + d);
                self.osd.poke();
            }
            Cmd::SetPosition(t) => {
                self.seek_to(t);
                self.osd.poke();
            }
            Cmd::Volume(v) => {
                self.clock.set_volume(v.clamp(0.0, 1.5) as f32);
            }
            // MPRIS: a rate of 0 means pause.
            Cmd::Rate(r) if r <= 0.0 => self.clock.pause(),
            Cmd::Rate(r) => self.set_speed(r.clamp(0.25, 3.0)),
            Cmd::Raise => {
                if let Some(w) = &self.window {
                    w.focus_window();
                }
            }
            Cmd::Quit => event_loop.exit(),
            Cmd::Next => {
                self.step_playlist(1);
            }
            Cmd::Previous => {
                self.step_playlist(-1);
            }
        }
        self.publish(true);
    }

    /// Sends state to MPRIS: at once when `now`, else at most twice a second.
    fn publish(&mut self, now: bool) {
        if self.mpris.is_none() || (!now && self.mpris_at.elapsed() < Duration::from_millis(500)) {
            return;
        }
        self.mpris_at = Instant::now();
        let s = mpris::State {
            playing: !self.clock.paused() && !self.ended,
            stopped: false,
            position: self.shown_pts,
            length: self.duration().unwrap_or(0),
            volume: if self.clock.muted() { 0.0 } else { self.clock.volume() as f64 },
            rate: self.clock.speed(),
            title: self.title.clone(),
            url: self.url.clone(),
        };
        if let Some(m) = &mut self.mpris {
            m.update(s);
        }
    }

    fn schedule(&mut self, event_loop: &ActiveEventLoop) {
        let paused_before = self.clock.paused() || self.ended;
        let seeking_before = self.seek_target.is_some();
        let ended_before = self.ended;
        let video = self.pump();
        // At the end of a file, go on with the next one in the folder.
        if self.ended && !ended_before && self.playlist_at.is_some_and(|i| i + 1 < self.playlist.len()) {
            self.step_playlist(1);
            self.schedule(event_loop);
            return;
        }
        // Publish at once when play state flips or a seek has landed.
        let landed = seeking_before && self.seek_target.is_none();
        self.publish(landed || paused_before != (self.clock.paused() || self.ended));
        let Some(window) = self.window.clone() else { return };
        let paused = self.clock.paused() || self.ended;
        let (redraw, ui) = self.osd.tick(paused, Instant::now());
        if redraw {
            window.request_redraw();
        }
        let hide = self.osd.hide_pointer();
        if hide != self.pointer_hidden {
            self.pointer_hidden = hide;
            window.set_cursor_visible(!hide);
        }
        let next = match (video, ui) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        match next {
            Some(at) => event_loop.set_control_flow(ControlFlow::WaitUntil(at)),
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }
}

/// Starts another Velo window (a separate process, so windows never stall
/// each other), optionally opening `file`.
fn spawn_window(file: Option<&std::path::Path>) {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("velo"));
    let mut cmd = std::process::Command::new(exe);
    if let Some(f) = file {
        cmd.arg(f);
    }
    if let Err(e) = cmd.stdin(std::process::Stdio::null()).spawn() {
        log::warn!("new window: {e}");
    }
}

fn usage() -> ! {
    eprintln!("usage: velo [--cpu | --gpu] [file...]");
    eprintln!("Without a file Velo shows its start screen; extra files open in their own windows.");
    eprintln!("keys: space/k pause, ←/→ 5 s, j/l 10 s, ↑/↓ or wheel volume, m mute, 0-9 jump, f or double-click fullscreen, q quit");
    std::process::exit(2);
}

/// Decodes as fast as possible and reports speed: `velo --bench [--cpu|--gpu] file [seconds]`.
fn bench(path: PathBuf, mode: velo_video::Mode, seconds: f64) {
    // Measures decoding as the player does it: GPU frames stay on the GPU.
    let zero_copy = std::env::var_os("VELO_NO_ZERO_COPY").is_none();
    velo_core::ZERO_COPY.store(zero_copy, std::sync::atomic::Ordering::Relaxed);
    let p = match Pipeline::start(path, mode, |_| None, || {}) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("velo: {e}");
            std::process::exit(1);
        }
    };
    let v = &p.info.video;
    println!("{}x{} {} via {}", v.width, v.height, v.codec, p.info.decoder);
    let start = Instant::now();
    let (mut n, mut first, mut last) = (0u64, None, 0);
    while start.elapsed().as_secs_f64() < seconds {
        match p.frames.recv_timeout(Duration::from_secs(5)) {
            Ok(Output::Frame { frame, .. }) => {
                n += 1;
                first.get_or_insert(frame.pts);
                last = frame.pts;
            }
            Ok(Output::End { .. }) => break,
            Ok(Output::Error(e)) => println!("error: {e}"),
            Ok(Output::Decoder(d)) => println!("switched to {d}"),
            Err(_) => {
                println!("stalled");
                break;
            }
        }
    }
    let t = start.elapsed().as_secs_f64();
    let media = (last - first.unwrap_or(0)) as f64 / 1e6;
    println!("{n} frames in {t:.2} s = {:.1} fps, {:.2}x realtime", n as f64 / t, media / t);
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("velo=info,warn,cros_codecs=off")).init();
    let mut mode = velo_video::Mode::Auto;
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut bench_secs = None;
    for a in std::env::args_os().skip(1) {
        match a.to_str() {
            Some("--bench") => bench_secs = Some(10.0),
            Some(n) if bench_secs.is_some() && !paths.is_empty() && n.parse::<f64>().is_ok() => {
                bench_secs = n.parse().ok()
            }
            Some("--cpu") => mode = velo_video::Mode::Cpu,
            Some("--gpu") => mode = velo_video::Mode::Gpu,
            Some("-h" | "--help") => usage(),
            _ => paths.push(PathBuf::from(a)),
        }
    }
    if let Some(s) = bench_secs {
        let Some(path) = paths.into_iter().next() else { usage() };
        bench(path, mode, s);
        return;
    }
    let mut paths = paths.into_iter();
    let path = paths.next().unwrap_or_default();
    for extra in paths {
        spawn_window(Some(&extra));
    }

    let event_loop = match EventLoop::<Wake>::with_user_event().build() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("velo: {e}");
            std::process::exit(1);
        }
    };
    let mut player = Player {
        path,
        mode,
        proxy: event_loop.create_proxy(),
        window: None,
        renderer: None,
        pipeline: None,
        clock: Clock::new(),
        generation: 0,
        next: None,
        seek_target: None,
        started: false,
        ended: false,
        last_click: None,
        error: None,
        osd: Osd::new(),
        painter: Painter::new(),
        press: None,
        swallow_release: false,
        last_scrub: Instant::now(),
        shown_pts: 0,
        pointer_hidden: false,
        title: String::new(),
        subtitle: String::new(),
        settings: Settings::load(),
        modifiers: ModifiersState::empty(),
        seek_cost: None,
        seek_distance: 0,
        seek_started: None,
        rapid_seek: false,
        previewed: false,
        mpris: None,
        mpris_at: Instant::now(),
        url: String::new(),
        positions: library::Positions::load(),
        recent: library::Recent::load(),
        welcome: None,
        playlist: Vec::new(),
        playlist_at: None,
        subs: None,
        subs_on: true,
        stats: std::env::var_os("VELO_STATS").map(|_| (0, 0, Instant::now())),
    };
    if let Err(e) = event_loop.run_app(&mut player) {
        eprintln!("velo: {e}");
        std::process::exit(1);
    }
    player.remember_position();
    // Stop decoding before the window goes away.
    player.pipeline = None;
    if (player.clock.volume() - player.settings.volume).abs() > 0.001 {
        player.settings.volume = player.clock.volume();
        player.settings.save();
    }
    if player.error.is_some() {
        std::process::exit(1);
    }
}
