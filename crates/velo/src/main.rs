//! velo — a pure-Rust video player.

mod clock;
mod inhibit;
mod library;
mod mpris;
mod osd;
mod pipeline;
mod playlist;
mod portal;
mod settings;
mod shot;
mod subs;
mod tracks;
mod welcome;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use velo_core::{Micros, VideoFrame};
use velo_render::ui::Painter;
use velo_render::{Aspect, Renderer};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::platform::wayland::WindowAttributesExtWayland;
use winit::window::{CursorIcon, Fullscreen, ResizeDirection, Window, WindowId};

use clock::Clock;
use osd::{Flash, Hit, Osd, Row, Setting, View};
use pipeline::{Output, Pipeline};
use playlist::{After, Playlist, Repeat};
use settings::{LONG_STEPS, SHORT_STEPS, SUB_SIZES, SeekMode, Settings, VOLUME_STEPS};
use tracks::SubTracks;

/// A seek may take this long before Auto mode lands on a keyframe instead.
const SEEK_BUDGET_MS: f64 = 350.0;
/// Speeds that [ and ] step through.
const SPEEDS: [f64; 9] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0, 3.0];
/// The ones offered in the settings panel.
const SPEED_CHOICES: [f64; 5] = [0.5, 1.0, 1.25, 1.5, 2.0];
const ASPECTS: [(&str, Aspect); 5] = [
    ("Asl", Aspect::Fit),
    ("To\u{2018}la", Aspect::Fill),
    ("Cho\u{2018}zish", Aspect::Stretch),
    ("16:9", Aspect::Ratio(16.0 / 9.0)),
    ("4:3", Aspect::Ratio(4.0 / 3.0)),
];
/// Picture adjustments offered, in percent.
const BRIGHTNESS: [i32; 5] = [-20, -10, 0, 10, 20];
const CONTRAST: [i32; 5] = [80, 90, 100, 115, 130];
const SATURATION: [i32; 5] = [0, 50, 100, 130, 160];
/// Subtitle delay changes offered, in milliseconds; 0 resets.
const DELAYS: [i64; 5] = [-500, -100, 0, 100, 500];
const ZOOM: std::ops::RangeInclusive<f32> = 0.25..=8.0;
/// Assumed length of a picture until two have been seen.
const DEFAULT_FRAME: Micros = 40_000;
/// Positions are saved this often, so a crash or power cut loses little.
const SAVE_EVERY: Duration = Duration::from_secs(30);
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
    /// A screenshot was written, or why not.
    Shot(Result<shot::Saved, String>),
}

/// `/home/me/x` as `~/x`.
fn tilde(path: String) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    match path.strip_prefix(&home) {
        Some(rest) if !home.is_empty() && rest.starts_with('/') => format!("~{rest}"),
        _ => path,
    }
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
    /// Videos in the current file's folder, and their names for display.
    playlist: Playlist,
    names: Vec<String>,
    /// Direction and wrapping of the move through the playlist that led to
    /// this file: if it cannot be played, the move goes on past it.
    advancing: Option<(isize, bool)>,
    /// Files in a row that could not be played, and what the last one said.
    failures: usize,
    failure: Option<String>,
    /// The decoder gave up before the first picture.
    broken: Option<String>,
    subs: SubTracks,
    /// Stream index of the audio track playing.
    audio_track: Option<usize>,
    /// Loop points: start, and end once it is set.
    loop_ab: Option<(Micros, Option<Micros>)>,
    /// Placement and tone of the picture.
    view: velo_render::View,
    /// Turn the file itself asks for, in quarters.
    file_quarters: u8,
    /// Show one more picture although playback is paused.
    stepping: bool,
    /// Pictures were stepped through, so sound has to catch up on resume.
    stepped: bool,
    /// The zoomed-in picture is being dragged.
    panning: bool,
    /// Length of a picture, and the last one received from the decoder.
    frame_time: Micros,
    last_pts: Option<Micros>,
    /// First picture since the last seek and how many followed it, for the
    /// frame rate of the file.
    run: (Micros, u32),
    /// Everything is decoded; playback is over at this media time.
    finish_at: Option<Micros>,
    /// Set while the UI has run out of pictures: only then does the decoder
    /// need to wake it.
    hungry: Arc<AtomicBool>,
    inhibitor: inhibit::Inhibitor,
    info_on: bool,
    decoder: &'static str,
    meter: Meter,
    saved_at: Instant,
    /// Log `meter` now and then (VELO_STATS=1).
    log_stats: bool,
}

/// Counts pictures shown and skipped as late.
struct Meter {
    shown: u32,
    late: u32,
    since: Instant,
    /// Pictures per second over the last full second, late ones in all.
    fps: f64,
    late_total: u32,
}

impl Meter {
    fn new() -> Self {
        Self { shown: 0, late: 0, since: Instant::now(), fps: 0.0, late_total: 0 }
    }

    fn late(&mut self) {
        self.late += 1;
        self.late_total += 1;
    }

    /// Counts a picture shown; true when a new second has been measured.
    fn shown(&mut self) -> bool {
        self.shown += 1;
        let t = self.since.elapsed().as_secs_f64();
        if t < 1.0 {
            return false;
        }
        self.fps = self.shown as f64 / t;
        (self.shown, self.late, self.since) = (0, 0, Instant::now());
        true
    }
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
        self.last_pts = None;
        self.finish_at = None;
        self.stepping = false;
        self.stepped = false;
        self.ended = false;
        self.clock.reset_to(to);
        if let Some(m) = &self.mpris {
            m.seeked(to);
        }
    }

    /// The next picture of the current seek, if the decoder has one ready.
    /// Whatever else it reports is dealt with here, so nothing is missed.
    fn poll_frame(&mut self) -> Option<VideoFrame> {
        loop {
            let frames = &self.pipeline.as_ref()?.frames;
            let out = match frames.try_recv() {
                Ok(o) => o,
                Err(_) => {
                    // Ask for a wake-up, then look again: a picture may have
                    // come in before the decoder could see the request.
                    self.hungry.store(true, Ordering::SeqCst);
                    frames.try_recv().ok()?
                }
            };
            match out {
                Output::Frame { generation, frame } if generation == self.generation => {
                    if let Some(d) = self.last_pts.map(|t| frame.pts - t)
                        && (1_000..=200_000).contains(&d)
                    {
                        self.frame_time = d;
                    }
                    self.run = if self.last_pts.is_some() { (self.run.0, self.run.1 + 1) } else { (frame.pts, 0) };
                    self.last_pts = Some(frame.pts);
                    return Some(frame);
                }
                Output::End { generation } if generation == self.generation => {
                    // The last picture is still to be seen for its full length
                    // and the sound in the device buffer to be heard.
                    let now = self.clock.now();
                    let picture = self.last_pts.map_or(now, |t| t + self.frame_time);
                    let end = picture.max(self.clock.sound_ends().unwrap_or(picture));
                    self.finish_at = Some(end.min(now.max(picture) + 2_000_000));
                    return None;
                }
                Output::Frame { .. } | Output::End { .. } => {}
                Output::Decoder(d) => {
                    self.decoder = d;
                    self.subtitle = self.subtitle.replace("GPU", "CPU");
                }
                Output::Error(e) => {
                    log::error!("{e}");
                    if !self.started {
                        self.broken = Some(e);
                        return None;
                    }
                    // Playing already: say so and carry on.
                    self.osd.flash(Flash::Text(format!("Xato: {e}")));
                    self.window().request_redraw();
                }
            }
        }
    }

    /// Takes what the decoder has produced and decides what to show.
    /// Returns when the UI should wake up next on its own.
    fn pump(&mut self) -> Option<Instant> {
        self.subs.collect(&self.pipeline.as_ref()?.cues);
        loop {
            if self.next.is_none() {
                let Some(frame) = self.poll_frame() else { break };
                // Accurate seek: decode from the keyframe, show from the target.
                // A frame lasting past the target still counts.
                if self.seek_target.is_some_and(|target| frame.pts + self.frame_time <= target) {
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
                self.next = Some(frame);
            }
            let Some(frame) = &self.next else { break };

            if !self.started {
                // The clock starts with the first picture, so nothing is skipped
                // while the decoder warms up.
                self.started = true;
                self.failures = 0;
                self.clock.set(frame.pts);
                self.clock.resume();
            }
            let seeking = self.seek_target.is_some();
            let now = self.clock.now();
            if frame.pts > now && !seeking && !self.stepping {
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
            let stepping = std::mem::take(&mut self.stepping);
            if stepping {
                self.clock.set(frame.pts);
            }
            // If the following frame is due too, this one is late: skip it.
            if !seeking
                && !stepping
                && let Some(after) = self.poll_frame()
            {
                let late = after.pts <= now;
                self.next = Some(after);
                if late {
                    self.meter.late();
                    continue;
                }
            }
            self.shown_pts = frame.pts;
            let late = self.meter.late;
            if self.meter.shown() && self.log_stats {
                log::info!("stats: {:.1} fps shown, {late} late frames skipped", self.meter.fps);
            }
            if let Some(r) = &mut self.renderer {
                r.upload(&frame);
            }
            self.window().request_redraw();
            // Go round again: the decoder wakes the UI only after it has been
            // found empty, so never stop before the next picture is in hand.
        }

        if self.next.is_none()
            && let Some(end) = self.finish_at
        {
            self.stepping = false;
            if self.seek_target.is_some() || self.clock.now() >= end {
                self.finish_at = None;
                self.ended = true;
            } else if !self.clock.paused() {
                return Some(self.clock.instant_of(end));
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
            if self.stepped {
                self.seek_to(self.shown_pts);
            }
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

        let (proxy, hungry) = (self.proxy.clone(), self.hungry.clone());
        hungry.store(true, Ordering::SeqCst);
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
            if hungry.swap(false, Ordering::SeqCst) {
                let _ = proxy.send_event(Wake::Frames);
            }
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
        self.broken = None;
        self.loop_ab = None;
        self.frame_time = DEFAULT_FRAME;
        self.last_pts = None;
        self.finish_at = None;
        self.stepping = false;
        self.stepped = false;
        self.meter = Meter::new();
        self.saved_at = Instant::now();
        self.decoder = pipeline.info.decoder;
        self.audio_track = pipeline.info.audio.as_ref().map(|a| a.index);
        self.subs.open(&self.path, &pipeline.info.subtitle_tracks);
        // Shape and tone carry over to the next file; the rest is per video.
        self.file_quarters = (pipeline.info.video.rotation / 90) as u8;
        self.view = velo_render::View {
            aspect: self.view.aspect,
            tone: self.view.tone,
            quarters: self.file_quarters,
            pixel_aspect: pipeline.info.video.pixel_aspect,
            ..Default::default()
        };
        self.playlist.open(&self.path);
        let file_name = |p: &PathBuf| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.names = self.playlist.items().iter().map(file_name).collect();

        let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let v = &pipeline.info.video;
        let engine = if pipeline.info.decoder.contains("vaapi") { "GPU" } else { "CPU" };
        let mut sub = format!("{}\u{00d7}{}  \u{00b7}  {}  \u{00b7}  {engine}", v.width, v.height, v.codec);
        if let (Some(i), n) = (self.playlist.at(), self.playlist.len())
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
        self.advancing = None;
        self.failures = 0;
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
        self.osd.close_panels();
        if let Some(r) = &mut self.renderer {
            r.forget_video();
        }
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
            .partition(|p| subs::is_subtitle(p));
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
        let text = match self.subs.load(path) {
            Some(name) => format!("Subtitr: {name}"),
            None => "Subtitr o\u{2018}qilmadi".into(),
        };
        self.osd.flash(Flash::Text(text));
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

    /// Plays the next (`1`) or previous (`-1`) video, passing over files that
    /// cannot be opened. Past the last one it wraps when `wrap` is set.
    fn advance(&mut self, dir: isize, wrap: bool) -> bool {
        self.remember_position();
        while self.failures < self.playlist.len().max(1) {
            let Some(path) = self.playlist.neighbour(dir, wrap) else {
                if self.pipeline.is_some() {
                    self.osd.flash(Flash::Text(if dir > 0 { "Oxirgi video".into() } else { "Birinchi video".into() }));
                    return false;
                }
                break;
            };
            // Move even if it fails, so the next try is the one after it.
            self.playlist.open(&path);
            self.advancing = Some((dir, wrap));
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            match self.start_file(path) {
                Ok(()) => return true,
                Err(e) => {
                    log::warn!("{name}: {e}");
                    self.failures += 1;
                    self.failure = Some(format!("{name} ochilmadi: {e}"));
                }
            }
        }
        let why = self.failure.take();
        self.show_welcome(why);
        false
    }

    fn step_playlist(&mut self, dir: isize) -> bool {
        self.failures = 0;
        let moved = self.advance(dir, self.settings.repeat == Repeat::All);
        if moved && self.seek_target.is_none() {
            // Unless resuming already says something.
            self.osd.flash(Flash::Text(self.title.clone()));
        }
        self.osd.poke();
        moved
    }

    /// The video has finished.
    fn on_end(&mut self) {
        if let Some((a, Some(_))) = self.loop_ab {
            self.seek_to(a);
            return;
        }
        match self.playlist.after_end(self.settings.repeat) {
            After::Replay => self.seek_to(0),
            After::Play(_) => {
                self.advance(1, self.settings.repeat == Repeat::All);
            }
            After::Stop => self.osd.poke(),
        }
    }

    /// The file opened but not one picture could be decoded.
    fn on_broken(&mut self, e: String) {
        let why = format!("{} ochilmadi: {e}", self.title);
        self.failures += 1;
        match self.advancing {
            Some((dir, wrap)) => {
                self.failure = Some(why);
                self.pipeline = None;
                self.advance(dir, wrap);
            }
            None => self.show_welcome(Some(why)),
        }
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }

    fn set_repeat(&mut self, r: Repeat) {
        self.settings.repeat = r;
        self.settings.save();
        self.osd.flash(Flash::Text(r.describe().into()));
        self.osd.poke();
    }

    fn set_shuffle(&mut self, on: bool) {
        self.settings.shuffle = on;
        self.settings.save();
        self.playlist.set_shuffle(on);
        self.osd.flash(Flash::Text(if on { "Aralash ijro yoqildi".into() } else { "Aralash ijro o\u{2018}chirildi".into() }));
        self.osd.poke();
    }

    /// Sets the loop start, then its end, then clears both.
    fn mark_loop(&mut self) {
        let t = self.shown_pts;
        let (points, text) = match self.loop_ab {
            None => (Some((t, None)), format!("A: {}", osd::format_time(t))),
            // Too short to loop, or before A: start again from here.
            Some((a, None)) if t < a + 200_000 => (Some((t, None)), format!("A: {}", osd::format_time(t))),
            Some((a, None)) => {
                (Some((a, Some(t))), format!("A-B takror: {} \u{2013} {}", osd::format_time(a), osd::format_time(t)))
            }
            Some(_) => (None, "A-B takror o\u{2018}chirildi".into()),
        };
        self.loop_ab = points;
        self.osd.flash(Flash::Text(text));
        self.osd.poke();
        if let Some((a, Some(_))) = points {
            self.seek_to(a);
        }
    }

    /// Shows the next (`1`) or previous (`-1`) picture, paused.
    fn step_frame(&mut self, dir: i32) {
        self.clock.pause();
        if dir > 0 {
            if !self.ended {
                self.stepping = true;
                self.stepped = true;
            }
        } else if self.shown_pts > 0 {
            // Half a picture back lands on the one before.
            self.seek_to(self.shown_pts - self.frame_time / 2);
            // No keyframe preview: it would flash an unrelated picture.
            self.rapid_seek = false;
            self.stepped = true;
        }
        self.osd.poke();
    }

    fn step_chapter(&mut self, dir: i32) {
        let Some(p) = &self.pipeline else { return };
        let chapters = &p.info.chapters;
        let now = self.seek_target.unwrap_or(self.shown_pts);
        let to = if dir > 0 {
            chapters.iter().find(|c| c.start > now + 100_000)
        } else {
            // Like music players: first back to the start of this one.
            chapters.iter().rev().find(|c| c.start < now - 3_000_000)
        };
        let text = match (to, chapters.is_empty()) {
            (_, true) => "Boblar yo\u{2018}q".into(),
            (None, _) if dir > 0 => "Oxirgi bob".into(),
            (Some(c), _) if !c.title.is_empty() => c.title.clone(),
            (c, _) => format!("Bob: {}", osd::format_time(c.map_or(0, |c| c.start))),
        };
        let to = to.map(|c| c.start).or((dir < 0 && !chapters.is_empty()).then_some(0));
        self.osd.flash(Flash::Text(text));
        self.osd.poke();
        if let Some(t) = to {
            self.seek_to(t);
        }
    }

    fn set_audio_track(&mut self, stream: usize) {
        let Some(p) = &self.pipeline else { return };
        let text = match p.set_audio(stream) {
            Ok(()) => {
                let i = p.info.audio_tracks.iter().position(|s| s.index == stream).unwrap_or(0);
                format!("Audio: {}", tracks::name(&p.info.audio_tracks[i], i))
            }
            Err(e) => {
                self.osd.flash(Flash::Text(format!("Audio: {e}")));
                return;
            }
        };
        self.audio_track = Some(stream);
        self.seek_to(self.shown_pts);
        self.osd.flash(Flash::Text(text));
    }

    fn cycle_audio(&mut self) {
        let Some(p) = &self.pipeline else { return };
        let all = &p.info.audio_tracks;
        if all.len() < 2 {
            self.osd.flash(Flash::Text(if all.is_empty() { "Audio yo\u{2018}q".into() } else { "Bitta audio trek bor".into() }));
            return;
        }
        let i = all.iter().position(|s| Some(s.index) == self.audio_track).map_or(0, |i| (i + 1) % all.len());
        self.set_audio_track(all[i].index);
    }

    fn set_zoom(&mut self, z: f32) {
        self.view.zoom = z.clamp(*ZOOM.start(), *ZOOM.end());
        // Snap to the natural size when passing close to it.
        if (self.view.zoom - 1.0).abs() < 0.02 {
            self.view.zoom = 1.0;
            self.view.pan = (0.0, 0.0);
        }
        self.osd.flash(Flash::Text(format!("Masshtab {:.0}%", self.view.zoom * 100.0)));
    }

    fn cycle_aspect(&mut self) {
        let i = ASPECTS.iter().position(|a| a.1 == self.view.aspect).unwrap_or(0);
        let (name, aspect) = ASPECTS[(i + 1) % ASPECTS.len()];
        self.view.aspect = aspect;
        self.osd.flash(Flash::Text(format!("Nisbat: {name}")));
    }

    fn rotate(&mut self) {
        self.view.quarters = (self.view.quarters + 1) % 4;
        let turned = (self.view.quarters + 4 - self.file_quarters) % 4;
        self.osd.flash(Flash::Text(format!("Burish {}\u{00b0}", turned as u32 * 90)));
    }

    fn delay_subtitles(&mut self, ms: i64) {
        self.subs.delay = if ms == 0 { 0 } else { self.subs.delay + ms * 1000 };
        self.osd.flash(Flash::Text(format!("Subtitr kechikishi {:+.1} s", self.subs.delay as f64 / 1e6)));
    }

    fn screenshot(&mut self) {
        let proxy = self.proxy.clone();
        match self.renderer.as_mut().and_then(Renderer::capture) {
            Some(s) => shot::save(s, &self.path, self.shown_pts, move |r| drop(proxy.send_event(Wake::Shot(r)))),
            None => self.osd.flash(Flash::Text("Kadrni rasmga olib bo\u{2018}lmadi".into())),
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

    /// Rows of the open settings tab.
    fn rows(&self) -> Vec<Row> {
        let secs = |s: &u32| if *s >= 60 && s % 60 == 0 { format!("{}m", s / 60) } else { format!("{s}s") };
        let row = |id, title: &str, options: Vec<String>, selected| Row { id, title: title.into(), options, selected };
        let strings = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let percent = |v: &[i32], sign: bool| {
            v.iter().map(|n| if sign && *n != 0 { format!("{n:+}") } else { format!("{n}") }).collect::<Vec<_>>()
        };
        let s = &self.settings;
        let near = |a: f32, b: i32| (a * 100.0 - b as f32).abs() < 0.5;
        match self.osd.tab {
            0 => vec![
                row(
                    Setting::Repeat,
                    "Video tugagach  R",
                    Repeat::ALL.iter().map(|r| r.label().into()).collect(),
                    Repeat::ALL.iter().position(|&r| r == s.repeat),
                ),
                row(
                    Setting::Speed,
                    "Tezlik  [ ]",
                    SPEED_CHOICES.iter().map(|&v| osd::format_speed(v)).collect(),
                    SPEED_CHOICES.iter().position(|v| (v - self.clock.speed()).abs() < 1e-3),
                ),
                row(
                    Setting::SeekShort,
                    "Sakrash  \u{2190} \u{2192}",
                    SHORT_STEPS.iter().map(secs).collect(),
                    SHORT_STEPS.iter().position(|&v| v == s.seek_short),
                ),
                row(
                    Setting::SeekLong,
                    "Uzoq sakrash  Shift / J L",
                    LONG_STEPS.iter().map(secs).collect(),
                    LONG_STEPS.iter().position(|&v| v == s.seek_long),
                ),
                row(
                    Setting::SeekMode,
                    "Sakrash rejimi",
                    SeekMode::ALL.iter().map(|m| m.label().into()).collect(),
                    SeekMode::ALL.iter().position(|&m| m == s.seek_mode),
                ),
            ],
            1 => {
                let tone = self.view.tone;
                vec![
                    row(
                        Setting::Aspect,
                        "Ekranga joylash  Z",
                        ASPECTS.iter().map(|a| a.0.into()).collect(),
                        ASPECTS.iter().position(|a| a.1 == self.view.aspect),
                    ),
                    row(
                        Setting::Rotation,
                        "Burish  T",
                        strings(&["0\u{00b0}", "90\u{00b0}", "180\u{00b0}", "270\u{00b0}"]),
                        Some(((self.view.quarters + 4 - self.file_quarters) % 4) as usize),
                    ),
                    row(
                        Setting::Brightness,
                        "Yorqinlik",
                        percent(&BRIGHTNESS, true),
                        BRIGHTNESS.iter().position(|&v| near(tone.brightness, v)),
                    ),
                    row(
                        Setting::Contrast,
                        "Kontrast, %",
                        percent(&CONTRAST, false),
                        CONTRAST.iter().position(|&v| near(tone.contrast, v)),
                    ),
                    row(
                        Setting::Saturation,
                        "Rang to\u{2018}yinganligi, %",
                        percent(&SATURATION, false),
                        SATURATION.iter().position(|&v| near(tone.saturation, v)),
                    ),
                ]
            }
            2 => {
                let all = self.pipeline.as_ref().map_or(&[][..], |p| &p.info.audio_tracks);
                let mut v = vec![row(
                    Setting::VolumeStep,
                    "Ovoz qadami  \u{2191} \u{2193}",
                    VOLUME_STEPS.iter().map(|v| format!("{v}%")).collect(),
                    VOLUME_STEPS.iter().position(|&v| v == s.volume_step),
                )];
                if !all.is_empty() {
                    v.push(row(
                        Setting::AudioTrack,
                        "Audio trek  A",
                        all.iter().enumerate().map(|(i, t)| tracks::short_name(t, i)).collect(),
                        all.iter().position(|t| Some(t.index) == self.audio_track),
                    ));
                }
                v
            }
            _ => {
                let mut names = vec!["O\u{2018}chiq".to_string()];
                names.extend(self.subs.names());
                vec![
                    row(Setting::SubTrack, "Subtitr  V", names, Some(self.subs.selected().map_or(0, |i| i + 1))),
                    row(
                        Setting::SubSize,
                        "Hajmi",
                        SUB_SIZES.iter().map(|v| v.1.into()).collect(),
                        SUB_SIZES.iter().position(|v| v.0 == s.sub_size),
                    ),
                    row(Setting::SubBox, "Orqa fon", vec!["Fonsiz".into(), "Qora fon".into()], Some(s.sub_box as usize)),
                    row(
                        Setting::SubDelay,
                        &format!("Kechikish  G H: {:+.1} s", self.subs.delay as f64 / 1e6),
                        DELAYS.iter().map(|&d| if d == 0 { "0".into() } else { format!("{:+.1}", d as f64 / 1e3) }).collect(),
                        (self.subs.delay == 0).then_some(2),
                    ),
                ]
            }
        }
    }

    fn choose(&mut self, row: Setting, i: u8) {
        fn pick<T: Copy>(v: &[T], i: u8) -> T {
            v[(i as usize).min(v.len() - 1)]
        }
        match row {
            Setting::SeekShort => self.settings.seek_short = pick(&SHORT_STEPS, i),
            Setting::SeekLong => self.settings.seek_long = pick(&LONG_STEPS, i),
            Setting::SeekMode => self.settings.seek_mode = pick(&SeekMode::ALL, i),
            Setting::VolumeStep => self.settings.volume_step = pick(&VOLUME_STEPS, i),
            Setting::SubSize => self.settings.sub_size = pick(&SUB_SIZES, i).0,
            Setting::SubBox => self.settings.sub_box = i == 1,
            Setting::Repeat => return self.set_repeat(pick(&Repeat::ALL, i)),
            Setting::Speed => return self.set_speed(pick(&SPEED_CHOICES, i)),
            Setting::Aspect => return self.view.aspect = pick(&ASPECTS, i).1,
            Setting::Rotation => return self.view.quarters = (self.file_quarters + i) % 4,
            Setting::Brightness => return self.view.tone.brightness = pick(&BRIGHTNESS, i) as f32 / 100.0,
            Setting::Contrast => return self.view.tone.contrast = pick(&CONTRAST, i) as f32 / 100.0,
            Setting::Saturation => return self.view.tone.saturation = pick(&SATURATION, i) as f32 / 100.0,
            Setting::SubDelay => return self.delay_subtitles(pick(&DELAYS, i)),
            Setting::SubTrack => return self.subs.select((i as usize).checked_sub(1)),
            Setting::AudioTrack => {
                let stream = self.pipeline.as_ref().and_then(|p| p.info.audio_tracks.get(i as usize)).map(|s| s.index);
                if let Some(s) = stream.filter(|&s| Some(s) != self.audio_track) {
                    self.set_audio_track(s);
                }
                return;
            }
        }
        self.settings.save();
    }

    /// Technical details for the overlay (key I).
    fn info(&self) -> Vec<String> {
        let Some(p) = self.pipeline.as_ref().filter(|_| self.info_on) else { return Vec::new() };
        let v = &p.info.video;
        let zero_copy = self.decoder.contains("vaapi") && velo_core::ZERO_COPY.load(Ordering::Relaxed);
        // Averaged: containers round times, so single steps vary.
        let frame = match self.last_pts {
            Some(t) if self.run.1 > 0 && t > self.run.0 => (t - self.run.0) as f64 / self.run.1 as f64,
            _ => self.frame_time as f64,
        };
        let mut lines = vec![
            format!(
                "Video: {}\u{00d7}{} {}, {}{}",
                v.width,
                v.height,
                v.codec,
                self.decoder,
                if zero_copy { ", zero-copy" } else { "" }
            ),
            format!(
                "Kadrlar: {:.2} fps faylda, {:.1} ekranda, {} kechikkan",
                1e6 / frame,
                self.meter.fps,
                self.meter.late_total
            ),
        ];
        if let Some(a) = p.info.audio_tracks.iter().find(|a| Some(a.index) == self.audio_track) {
            lines.push(format!("Audio: {} {} Hz, {} kanal", a.codec, a.sample_rate, a.channels));
        }
        if let Some(r) = &self.renderer {
            lines.push(format!("GPU: {}", r.adapter_name()));
        }
        let ms = self.shown_pts / 1000;
        lines.push(format!("Vaqt: {}.{:03}, tezlik {}", osd::format_time(self.shown_pts), ms % 1000, osd::format_speed(self.clock.speed())));
        if let Some(c) = osd::chapter_at(&p.info.chapters, self.shown_pts) {
            lines.push(format!("Bob: {}", c.title));
        }
        lines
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
                "=" | "+" if self.pipeline.is_some() => self.set_zoom(self.view.zoom * 1.1),
                "-" | "_" if self.pipeline.is_some() => self.set_zoom(self.view.zoom / 1.1),
                "0" if self.pipeline.is_some() => self.set_zoom(1.0),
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
            Key::Named(NamedKey::ArrowRight) if ctrl => self.step_chapter(1),
            Key::Named(NamedKey::ArrowLeft) if ctrl => self.step_chapter(-1),
            Key::Named(NamedKey::Tab) => self.osd.toggle_list(self.playlist.at(), self.playlist.len()),
            Key::Named(NamedKey::F1) => self.osd.toggle_help(),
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
            Key::Named(NamedKey::Escape) if self.osd.close_panels() => {}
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
                "s" | "S" => self.osd.toggle_settings(),
                "?" => self.osd.toggle_help(),
                "r" | "R" => self.set_repeat(self.settings.repeat.cycle()),
                "x" | "X" => self.set_shuffle(!self.settings.shuffle),
                "b" | "B" => self.mark_loop(),
                "." | ">" => self.step_frame(1),
                "," | "<" => self.step_frame(-1),
                "c" | "C" => self.screenshot(),
                "i" | "I" => self.info_on = !self.info_on,
                "z" | "Z" => self.cycle_aspect(),
                "t" | "T" => self.rotate(),
                "a" | "A" => self.cycle_audio(),
                "g" | "G" => self.delay_subtitles(-100),
                "h" | "H" => self.delay_subtitles(100),
                "v" => {
                    let text = self.subs.toggle();
                    self.osd.flash(Flash::Text(text));
                }
                "V" => {
                    let text = self.subs.cycle();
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
        // A zoomed-in picture is dragged around inside the window.
        if self.view.zoom > 1.0
            && let Some(p) = &mut self.press
            && p.hit == Hit::Video
        {
            let (dx, dy) = (x - p.at.0, y - p.at.1);
            if self.panning || (dx * dx + dy * dy).sqrt() > DRAG_SLOP {
                self.panning = true;
                p.at = (x, y);
                self.last_click = None;
                let (w, h) = self.logical_size();
                if let Some(r) = &self.renderer {
                    r.pan(&mut self.view, (2.0 * dx / w, -2.0 * dy / h));
                }
            }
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
            None if matches!(self.osd.hover, Hit::Video | Hit::TopBar | Hit::Panel | Hit::None) => CursorIcon::Default,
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
        if matches!(hit, Hit::Video | Hit::TopBar | Hit::None) && self.osd.close_panels() {
            // A click outside the open panel just closes it.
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
            Hit::Gear => self.osd.toggle_settings(),
            Hit::Tab(t) => self.osd.tab = t,
            Hit::Previous => {
                self.step_playlist(-1);
            }
            Hit::Next => {
                self.step_playlist(1);
            }
            Hit::Repeat => self.set_repeat(self.settings.repeat.cycle()),
            Hit::Shuffle => self.set_shuffle(!self.settings.shuffle),
            Hit::List => self.osd.toggle_list(self.playlist.at(), self.playlist.len()),
            Hit::Shot => self.screenshot(),
            Hit::Item(i) => {
                if self.playlist.at() != Some(i)
                    && let Some(p) = self.playlist.items().get(i).cloned()
                {
                    self.open_here(p);
                }
            }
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
        if std::mem::take(&mut self.panning) {
            self.press = None;
            return;
        }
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
            rows: if self.osd.settings_open { self.rows() } else { Vec::new() },
            repeat: self.settings.repeat,
            shuffle: self.settings.shuffle,
            list: &self.names,
            list_at: self.playlist.at(),
            chapters: self.pipeline.as_ref().map_or(&[], |p| &p.info.chapters),
            loop_ab: self.loop_ab,
            info: self.info(),
            caption_box: self.settings.sub_box,
            caption_scale: self.settings.sub_size as f32 / 100.0,
            speed: self.clock.speed(),
            caption: self.subs.at(self.shown_pts),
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
            Some(p) => {
                let (w, h) = p.info.video.display_size();
                (w.max(320.0), h.max(180.0))
            }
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
            repeat: self.settings.repeat,
            shuffle: self.settings.shuffle,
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

    // `about_to_wait` follows every batch of events and does the scheduling.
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
            Wake::Shot(r) => {
                let text = match r {
                    Ok(s) => {
                        log::info!("screenshot: {}", s.path.display());
                        let copied = if s.copied { " va nusxalandi" } else { "" };
                        let dir = s.path.parent().unwrap_or(&s.path).display().to_string();
                        format!("Kadr saqlandi{copied}: {}", tilde(dir))
                    }
                    Err(e) => format!("Rasm saqlanmadi: {e}"),
                };
                self.osd.flash(Flash::Text(text));
            }
            Wake::Frames => {}
        }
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
                if subs::is_subtitle(&path) =>
            {
                self.load_subtitles(&path);
                self.window().request_redraw();
            }
            WindowEvent::DroppedFile(path) => self.open_here(path),
            WindowEvent::RedrawRequested => {
                self.paint_overlay();
                if let Some(r) = &mut self.renderer {
                    r.view = self.view;
                }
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
                if steps != 0.0 && self.osd.over_list() {
                    self.osd.scroll_list(if steps > 0.0 { -3 } else { 3 });
                    self.window().request_redraw();
                } else if steps != 0.0 && self.pipeline.is_some() && self.modifiers.control_key() {
                    self.set_zoom(self.view.zoom * 1.1f32.powf(steps.clamp(-3.0, 3.0)));
                    self.window().request_redraw();
                } else if steps != 0.0 {
                    self.volume_by(self.volume_step() * steps.clamp(-3.0, 3.0));
                    self.window().request_redraw();
                }
            }
            _ => {}
        }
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
            Cmd::Repeat(r) => self.set_repeat(r),
            Cmd::Shuffle(on) => self.set_shuffle(on),
            Cmd::Open(p) => self.open_here(p),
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
            repeat: self.settings.repeat,
            shuffle: self.settings.shuffle,
        };
        if let Some(m) = &mut self.mpris {
            m.update(s);
        }
    }

    fn schedule(&mut self, event_loop: &ActiveEventLoop) {
        let paused_before = self.clock.paused() || self.ended;
        let seeking_before = self.seek_target.is_some();
        let ended_before = self.ended;
        let shown_before = self.shown_pts;
        let video = self.pump();
        if let Some(e) = self.broken.take() {
            self.on_broken(e);
            self.schedule(event_loop);
            return;
        }
        // At the end go on as the repeat mode says; not while the seek bar is
        // being dragged, which may pass the end by accident.
        if self.ended && !ended_before && !self.osd.scrubbing {
            self.on_end();
            if !self.ended {
                self.schedule(event_loop);
                return;
            }
        }
        // Playing across the end of the A-B loop (seeking past it is allowed).
        if let Some((a, Some(b))) = self.loop_ab
            && !seeking_before
            && !self.clock.paused()
            && shown_before < b
            && self.shown_pts >= b
        {
            self.seek_to(a);
            self.schedule(event_loop);
            return;
        }
        // Publish at once when play state flips or a seek has landed.
        let landed = (seeking_before && self.seek_target.is_none()) || (self.stepped && self.shown_pts != shown_before);
        self.publish(landed || paused_before != (self.clock.paused() || self.ended));
        let Some(window) = self.window.clone() else { return };
        let paused = self.clock.paused() || self.ended;
        let playing = !paused && self.pipeline.is_some();
        self.inhibitor.set(playing);
        if playing && self.saved_at.elapsed() >= SAVE_EVERY {
            self.saved_at = Instant::now();
            self.remember_position();
        }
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
    eprintln!("Press F1 in the player for the list of keys.");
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
        playlist: Playlist::default(),
        names: Vec::new(),
        advancing: None,
        failures: 0,
        failure: None,
        broken: None,
        subs: SubTracks::default(),
        audio_track: None,
        loop_ab: None,
        view: velo_render::View::default(),
        file_quarters: 0,
        stepping: false,
        stepped: false,
        panning: false,
        frame_time: DEFAULT_FRAME,
        last_pts: None,
        run: (0, 0),
        finish_at: None,
        hungry: Arc::default(),
        inhibitor: inhibit::Inhibitor::new(),
        info_on: false,
        decoder: "",
        meter: Meter::new(),
        saved_at: Instant::now(),
        log_stats: std::env::var_os("VELO_STATS").is_some(),
    };
    player.playlist.set_shuffle(player.settings.shuffle);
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
}
