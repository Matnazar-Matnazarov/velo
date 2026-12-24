//! velo — a pure-Rust video player.

mod clock;
mod inhibit;
mod lang;
mod library;
mod mpris;
mod osd;
mod pipeline;
mod playlist;
mod portal;
mod scale;
mod settings;
mod shot;
mod subs;
mod thumbs;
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
use lang::{Lang, fill, t};
use osd::{Cover, Flash, Hit, Osd, Row, STRIP, Setting, View};
use pipeline::{Output, Pipeline};
use playlist::{After, Playlist, Repeat};
use settings::{LONG_STEPS, SHORT_STEPS, SUB_SIZES, SeekMode, Settings, VOLUME_STEPS};
use thumbs::{Key as Thumb, Made, Shelf, Thumbs};
use tracks::SubTracks;

/// A seek may take this long before Auto mode lands on a keyframe instead.
const SEEK_BUDGET_MS: f64 = 350.0;
/// Speeds that [ and ] step through.
const SPEEDS: [f64; 9] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0, 3.0];
/// The ones offered in the settings panel.
const SPEED_CHOICES: [f64; 5] = [0.5, 1.0, 1.25, 1.5, 2.0];
const ASPECTS: [Aspect; 5] =
    [Aspect::Fit, Aspect::Fill, Aspect::Stretch, Aspect::Ratio(16.0 / 9.0), Aspect::Ratio(4.0 / 3.0)];
/// Picture adjustments offered, in percent.
const BRIGHTNESS: [i32; 5] = [-20, -10, 0, 10, 20];
const CONTRAST: [i32; 5] = [80, 90, 100, 115, 130];
const SATURATION: [i32; 5] = [0, 50, 100, 130, 160];
/// Shortest A-B range.
const MIN_RANGE: Micros = 200_000;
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
    /// A cover, a frame of the A-B range or a picture of a preview.
    Made(Made),
}

fn aspect_names() -> [&'static str; ASPECTS.len()] {
    [t().aspect_fit, t().aspect_fill, t().aspect_stretch, "16:9", "4:3"]
}

fn size_names() -> [&'static str; SUB_SIZES.len()] {
    [t().size_small, t().size_medium, t().size_large, t().size_huge]
}

fn percent(v: f32) -> String {
    format!("{:.0}", v * 100.0)
}

fn seconds(t: Micros) -> String {
    format!("{:+.1}", t as f64 / 1e6)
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
    thumbs: Thumbs,
    /// Pictures made so far.
    shelf: Shelf,
    /// Size of the preview picture; `None` until the first one is there.
    preview: Option<(u32, u32)>,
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
    /// Playback stopped at the end of the A-B range; playing on starts at A.
    range_done: bool,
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
        self.range_done = false;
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
                    self.osd.flash(Flash::Text(fill(t().error, &[&e])));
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
        if self.ended || self.range_done {
            self.seek_to(self.range_start());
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
        self.osd.marking = None;
        self.range_done = false;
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
            self.show_welcome(Some(fill(t().cannot_open, &[&name, &e])));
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
            Some(name) => fill(t().subtitle, &[&name]),
            None => t().subtitle_unreadable.into(),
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
        if let Some(at) = self.positions.get(&self.path) {
            self.seek_to(at);
            self.osd.flash(Flash::Text(fill(t().resuming, &[&osd::format_time(at)])));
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
                    self.osd.flash(Flash::Text(if dir > 0 { t().last_video } else { t().first_video }.into()));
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
                    self.failure = Some(fill(t().cannot_open, &[&name, &e]));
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

    /// Where playing again starts: A while an A-B range is set.
    fn range_start(&self) -> Micros {
        match self.loop_ab {
            Some((a, Some(_))) => a,
            _ => 0,
        }
    }

    /// The video has finished, or playback has reached B: the end of an A-B
    /// range counts as the end of the video, so the repeat mode decides what
    /// follows. Going on to another video drops the range.
    fn on_end(&mut self) {
        match self.playlist.after_end(self.settings.repeat) {
            After::Replay => self.seek_to(self.range_start()),
            After::Play(_) => {
                self.advance(1, self.settings.repeat == Repeat::All);
            }
            After::Stop => self.osd.poke(),
        }
    }

    /// The file opened but not one picture could be decoded.
    fn on_broken(&mut self, e: String) {
        let why = fill(t().cannot_open, &[&self.title, &e]);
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
        self.osd.flash(Flash::Text(if on { t().shuffle_on } else { t().shuffle_off }.into()));
        self.osd.poke();
    }

    /// Sets the start of the A-B range, then its end, then clears both.
    fn mark_loop(&mut self) {
        let now = self.shown_pts;
        let time = osd::format_time;
        let (points, text) = match self.loop_ab {
            // Too short, or before A: start again from here.
            Some((a, None)) if now >= a + MIN_RANGE => {
                let (from, to) = (time(a), time(now));
                let looping = self.settings.repeat == Repeat::One;
                let text = if looping { fill(t().range_loop, &[&from, &to]) } else { format!("A\u{2013}B: {from} \u{2013} {to}") };
                (Some((a, Some(now))), text)
            }
            None | Some((_, None)) => (Some((now, None)), format!("A: {}", time(now))),
            Some(_) => (None, t().range_off.into()),
        };
        self.loop_ab = points;
        self.range_done = false;
        self.osd.flash(Flash::Text(text));
        self.osd.poke();
        if let Some((a, Some(_))) = points {
            self.seek_to(a);
        }
    }

    /// Moves the mark held by the pointer to `x`; the picture follows it.
    fn drag_mark(&mut self, x: f32, force: bool) {
        let (Some(end), Some((a, b)), Some(d)) = (self.osd.marking, self.loop_ab, self.duration()) else { return };
        let to = (d as f64 * self.osd.seek_fraction(x) as f64) as Micros;
        let to = match (end, b) {
            (true, _) => to.max(a + MIN_RANGE),
            (false, Some(b)) => to.min(b - MIN_RANGE).max(0),
            (false, None) => to,
        };
        self.loop_ab = Some(if end { (a, Some(to)) } else { (to, b) });
        let now = Instant::now();
        if force || now - self.last_scrub >= SCRUB_EVERY {
            self.last_scrub = now;
            self.seek_to(to);
            self.shown_pts = to;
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
            (_, true) => t().no_chapters.into(),
            (None, _) if dir > 0 => t().last_chapter.into(),
            (Some(c), _) if !c.title.is_empty() => c.title.clone(),
            (c, _) => fill(t().chapter, &[&osd::format_time(c.map_or(0, |c| c.start))]),
        };
        let to = to.map(|c| c.start).or((dir < 0 && !chapters.is_empty()).then_some(0));
        self.osd.flash(Flash::Text(text));
        self.osd.poke();
        if let Some(to) = to {
            self.seek_to(to);
        }
    }

    fn set_audio_track(&mut self, stream: usize) {
        let Some(p) = &self.pipeline else { return };
        let text = match p.set_audio(stream) {
            Ok(()) => {
                let i = p.info.audio_tracks.iter().position(|s| s.index == stream).unwrap_or(0);
                fill(t().audio, &[&tracks::name(&p.info.audio_tracks[i], i)])
            }
            Err(e) => {
                self.osd.flash(Flash::Text(fill(t().audio, &[&e])));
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
            self.osd.flash(Flash::Text(if all.is_empty() { t().no_audio } else { t().one_audio }.into()));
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
        self.osd.flash(Flash::Text(fill(t().zoom, &[&percent(self.view.zoom)])));
    }

    fn cycle_aspect(&mut self) {
        let i = ASPECTS.iter().position(|&a| a == self.view.aspect).map_or(0, |i| (i + 1) % ASPECTS.len());
        self.view.aspect = ASPECTS[i];
        self.osd.flash(Flash::Text(fill(t().aspect, &[&aspect_names()[i]])));
    }

    fn rotate(&mut self) {
        self.view.quarters = (self.view.quarters + 1) % 4;
        let turned = (self.view.quarters + 4 - self.file_quarters) % 4;
        self.osd.flash(Flash::Text(fill(t().turned, &[&(turned as u32 * 90)])));
    }

    fn delay_subtitles(&mut self, ms: i64) {
        self.subs.delay = if ms == 0 { 0 } else { self.subs.delay + ms * 1000 };
        self.osd.flash(Flash::Text(fill(t().subtitle_delay, &[&seconds(self.subs.delay)])));
    }

    fn screenshot(&mut self) {
        let proxy = self.proxy.clone();
        match self.renderer.as_mut().and_then(Renderer::capture) {
            Some(s) => shot::save(s, &self.path, self.shown_pts, move |r| drop(proxy.send_event(Wake::Shot(r)))),
            None => self.osd.flash(Flash::Text(t().shot_failed.into())),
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
        self.osd.flash(Flash::Text(fill(t().speed, &[&osd::format_speed(speed)])));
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
            self.osd.flash(Flash::Text(fill(t().speed, &[&osd::format_speed(cur)])));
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
        let secs = |s: &u32| if *s >= 60 && s.is_multiple_of(60) { format!("{}m", s / 60) } else { format!("{s}s") };
        let row = |id, title: &str, options: Vec<String>, selected| Row { id, title: title.into(), options, selected };
        let strings = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let numbers = |v: &[i32], sign: bool| {
            v.iter().map(|n| if sign && *n != 0 { format!("{n:+}") } else { format!("{n}") }).collect::<Vec<_>>()
        };
        let s = &self.settings;
        let near = |a: f32, b: i32| (a * 100.0 - b as f32).abs() < 0.5;
        match self.osd.tab {
            0 => vec![
                row(
                    Setting::Repeat,
                    t().when_over,
                    Repeat::ALL.iter().map(|r| r.label().into()).collect(),
                    Repeat::ALL.iter().position(|&r| r == s.repeat),
                ),
                row(
                    Setting::Speed,
                    t().speed_row,
                    SPEED_CHOICES.iter().map(|&v| osd::format_speed(v)).collect(),
                    SPEED_CHOICES.iter().position(|v| (v - self.clock.speed()).abs() < 1e-3),
                ),
                row(
                    Setting::SeekShort,
                    t().seek_short,
                    SHORT_STEPS.iter().map(secs).collect(),
                    SHORT_STEPS.iter().position(|&v| v == s.seek_short),
                ),
                row(
                    Setting::SeekLong,
                    t().seek_long,
                    LONG_STEPS.iter().map(secs).collect(),
                    LONG_STEPS.iter().position(|&v| v == s.seek_long),
                ),
                row(
                    Setting::SeekMode,
                    t().seek_mode,
                    SeekMode::ALL.iter().map(|m| m.label().into()).collect(),
                    SeekMode::ALL.iter().position(|&m| m == s.seek_mode),
                ),
                row(
                    Setting::Language,
                    // Readable in whatever language the player is in now.
                    "Til \u{00b7} Язык \u{00b7} Language",
                    std::iter::once(t().language_auto).chain(Lang::ALL.map(Lang::name)).map(String::from).collect(),
                    Some(s.language.map_or(0, |l| l as usize + 1)),
                ),
            ],
            1 => {
                let tone = self.view.tone;
                vec![
                    row(
                        Setting::Aspect,
                        t().aspect_row,
                        strings(&aspect_names()),
                        ASPECTS.iter().position(|&a| a == self.view.aspect),
                    ),
                    row(
                        Setting::Rotation,
                        t().rotation_row,
                        strings(&["0\u{00b0}", "90\u{00b0}", "180\u{00b0}", "270\u{00b0}"]),
                        Some(((self.view.quarters + 4 - self.file_quarters) % 4) as usize),
                    ),
                    row(
                        Setting::Brightness,
                        t().brightness,
                        numbers(&BRIGHTNESS, true),
                        BRIGHTNESS.iter().position(|&v| near(tone.brightness, v)),
                    ),
                    row(
                        Setting::Contrast,
                        t().contrast,
                        numbers(&CONTRAST, false),
                        CONTRAST.iter().position(|&v| near(tone.contrast, v)),
                    ),
                    row(
                        Setting::Saturation,
                        t().saturation,
                        numbers(&SATURATION, false),
                        SATURATION.iter().position(|&v| near(tone.saturation, v)),
                    ),
                ]
            }
            2 => {
                let all = self.pipeline.as_ref().map_or(&[][..], |p| &p.info.audio_tracks);
                let mut v = vec![row(
                    Setting::VolumeStep,
                    t().volume_step,
                    VOLUME_STEPS.iter().map(|v| format!("{v}%")).collect(),
                    VOLUME_STEPS.iter().position(|&v| v == s.volume_step),
                )];
                if !all.is_empty() {
                    v.push(row(
                        Setting::AudioTrack,
                        t().audio_track,
                        all.iter().enumerate().map(|(i, t)| tracks::short_name(t, i)).collect(),
                        all.iter().position(|t| Some(t.index) == self.audio_track),
                    ));
                }
                v
            }
            _ => {
                let mut names = vec![t().off.to_string()];
                names.extend(self.subs.names());
                vec![
                    row(Setting::SubTrack, t().subtitle_row, names, Some(self.subs.selected().map_or(0, |i| i + 1))),
                    row(
                        Setting::SubSize,
                        t().size,
                        strings(&size_names()),
                        SUB_SIZES.iter().position(|&v| v == s.sub_size),
                    ),
                    row(Setting::SubBox, t().background, strings(&[t().background_none, t().background_black]), Some(s.sub_box as usize)),
                    row(
                        Setting::SubDelay,
                        &fill(t().delay_row, &[&seconds(self.subs.delay)]),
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
            Setting::SubSize => self.settings.sub_size = pick(&SUB_SIZES, i),
            Setting::SubBox => self.settings.sub_box = i == 1,
            Setting::Language => {
                self.settings.language = (i as usize).checked_sub(1).and_then(|i| Lang::ALL.get(i)).copied();
                lang::set(self.settings.language);
            }
            Setting::Repeat => return self.set_repeat(pick(&Repeat::ALL, i)),
            Setting::Speed => return self.set_speed(pick(&SPEED_CHOICES, i)),
            Setting::Aspect => return self.view.aspect = pick(&ASPECTS, i),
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
            fill(
                t().info_frames,
                &[&format!("{:.2}", 1e6 / frame), &format!("{:.1}", self.meter.fps), &self.meter.late_total],
            ),
        ];
        if let Some(a) = p.info.audio_tracks.iter().find(|a| Some(a.index) == self.audio_track) {
            lines.push(fill(t().info_audio, &[&a.codec, &a.sample_rate, &a.channels]));
        }
        if let Some(r) = &self.renderer {
            lines.push(format!("GPU: {}", r.adapter_name()));
        }
        let ms = self.shown_pts / 1000;
        let time = format!("{}.{:03}", osd::format_time(self.shown_pts), ms % 1000);
        lines.push(fill(t().info_time, &[&time, &osd::format_speed(self.clock.speed())]));
        if let Some(c) = osd::chapter_at(&p.info.chapters, self.shown_pts) {
            lines.push(fill(t().chapter, &[&c.title]));
        }
        lines
    }

    fn volume_step(&self) -> f32 {
        self.settings.volume_step as f32 / 100.0
    }

    fn volume_by(&mut self, d: f32) {
        let v = self.clock.change_volume(d);
        self.osd.flash(Flash::Text(fill(t().volume, &[&percent(v)])));
    }

    fn toggle_mute(&mut self) {
        let m = self.clock.toggle_mute();
        let v = self.clock.volume();
        self.osd.flash(Flash::Text(if m { t().muted.into() } else { fill(t().volume, &[&percent(v)]) }));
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
        let (size, edge) = (self.logical_size(), self.edge_at((x, y)));
        if let Some(w) = &mut self.welcome {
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
        if self.osd.marking.is_some() {
            self.drag_mark(x, false);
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
            Hit::Range => self.mark_loop(),
            Hit::Mark(end) => self.osd.marking = Some(end),
            Hit::Strip => {
                if let (Some((a, Some(b))), Some(f)) = (self.loop_ab, self.osd.strip_fraction(x)) {
                    self.seek_to(a + ((b - a) as f64 * f as f64) as Micros);
                }
            }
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
        if self.osd.marking.is_some() {
            if let Some((x, _)) = self.osd.pointer {
                self.drag_mark(x, true);
            }
            self.osd.marking = None;
            self.osd.poke();
            // The new range from its start.
            if let Some((a, _)) = self.loop_ab {
                self.seek_to(a);
            }
        }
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
        let rows = if self.osd.settings_open { self.rows() } else { Vec::new() };
        self.osd.arrange(size, self.names.len(), &rows);
        let covers = self.covers();
        let strip = self.strip();
        let peek = self.peek();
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
            rows,
            repeat: self.settings.repeat,
            shuffle: self.settings.shuffle,
            list: &self.names,
            list_at: self.playlist.at(),
            covers,
            preview: self.previewed_item().zip(self.preview),
            strip,
            peek,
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

    /// What is known about the playlist items in view.
    fn covers(&mut self) -> Vec<Cover> {
        let items = self.playlist.items().get(self.osd.visible_items()).unwrap_or_default();
        items
            .iter()
            .map(|p| {
                let key = Thumb::Cover(p.clone());
                let facts = self.shelf.facts(p);
                Cover {
                    tile: self.shelf.get(&key),
                    broken: self.shelf.failed(&key),
                    duration: facts.and_then(|f| f.duration),
                    size: facts.map(|f| f.size),
                }
            })
            .collect()
    }

    /// Frames wanted of the A-B range; none while a mark is being moved.
    fn strip_keys(&self) -> Option<[Thumb; STRIP]> {
        let Some((a, Some(b))) = self.loop_ab.filter(|_| self.osd.marking.is_none()) else { return None };
        Some(osd::strip_times((a, b)).map(|at| Thumb::Frame(self.path.clone(), at)))
    }

    fn strip(&mut self) -> [Option<usize>; STRIP] {
        self.strip_keys().map_or([None; STRIP], |keys| keys.map(|k| self.shelf.get(&k)))
    }

    /// Picture wanted for the place on the seek bar under the pointer.
    fn peek_key(&self) -> Option<Thumb> {
        Some(Thumb::Peek(self.path.clone(), self.osd.peeked(self.duration()?)?))
    }

    /// The nearest one there is, so that something shows while it is made.
    fn peek(&mut self) -> Option<(usize, f32)> {
        let Some(Thumb::Peek(_, at)) = self.peek_key() else { return None };
        let (w, h) = self.pipeline.as_ref()?.info.video.display_size();
        let within = 6 * osd::peek_step(self.duration()?);
        let tile = self.shelf.nearest(&self.path, at, within)?;
        Some((tile, (w / h.max(1.0)) as f32))
    }

    /// The playlist item under the pointer.
    fn previewed_item(&self) -> Option<usize> {
        match self.osd.hover {
            Hit::Item(i) if self.osd.list_open && i < self.playlist.len() => Some(i),
            _ => None,
        }
    }

    /// Asks for the pictures the controls need and do not have yet.
    fn order_thumbs(&mut self) {
        if self.welcome.is_some() || self.pipeline.is_none() {
            self.thumbs.want(Vec::new());
            self.thumbs.play(None);
            self.preview = None;
            return;
        }
        let items = self.playlist.items().get(self.osd.visible_items()).unwrap_or_default();
        let covers = items.iter().map(|p| Thumb::Cover(p.clone()));
        let frames = self.strip_keys().into_iter().flatten();
        let mut wanted: Vec<Thumb> = self.peek_key().into_iter().chain(covers).chain(frames).collect();
        wanted.retain(|k| self.shelf.missing(k));
        self.thumbs.want(wanted);
        let video = self.previewed_item().and_then(|i| self.playlist.items().get(i));
        if self.thumbs.play(video.map(PathBuf::as_path)) {
            self.preview = None;
        }
    }

    fn on_made(&mut self, m: Made) {
        match m {
            Made::Tile { key, rgba, facts } => {
                if let (Some(slot), Some(rgba)) = (self.shelf.put(key, rgba.is_some(), facts), rgba) {
                    self.painter.set_tile(slot, rgba);
                }
            }
            Made::Preview { path, size, rgba } => {
                // One from before the pointer moved on may still arrive.
                if self.thumbs.playing() != Some(path.as_path()) {
                    return;
                }
                self.painter.set_preview(size, rgba);
                self.preview = Some(size);
            }
        }
        if let Some(w) = &self.window {
            w.request_redraw();
        }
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
            failed = Some(fill(t().cannot_open, &[&name, &e]));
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
                        let dir = s.path.parent().unwrap_or(&s.path).display().to_string();
                        fill(if s.copied { t().shot_copied } else { t().shot_saved }, &[&tilde(dir)])
                    }
                    Err(e) => fill(t().shot_unsaved, &[&e]),
                };
                self.osd.flash(Flash::Text(text));
            }
            Wake::Made(m) => self.on_made(m),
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
                let size = self.logical_size();
                let rows = if self.osd.settings_open { self.rows() } else { Vec::new() };
                self.osd.arrange(size, self.names.len(), &rows);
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
                self.clock.set_volume(v.clamp(0.0, velo_audio::MAX_VOLUME as f64) as f32);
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
        // At the end go on as the repeat mode says; not while the seek bar or
        // a mark is being dragged, which may pass the end by accident.
        if self.ended && !ended_before && !self.osd.scrubbing && self.osd.marking.is_none() {
            self.on_end();
            if !self.ended {
                self.schedule(event_loop);
                return;
            }
        }
        // Playing across the end of the A-B range (seeking past it is allowed).
        if let Some((_, Some(b))) = self.loop_ab
            && !seeking_before
            && self.osd.marking.is_none()
            && !self.clock.paused()
            && shown_before < b
            && self.shown_pts >= b
        {
            let generation = self.generation;
            let file = self.path.clone();
            self.on_end();
            if self.generation != generation || self.path != file || self.pipeline.is_none() {
                self.schedule(event_loop);
                return;
            }
            // Nothing follows: stay on the last picture of the range.
            self.clock.pause();
            self.range_done = true;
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
        self.order_thumbs();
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
        thumbs: Thumbs::new(event_loop.create_proxy(), mode),
        shelf: Shelf::default(),
        preview: None,
        advancing: None,
        failures: 0,
        failure: None,
        broken: None,
        subs: SubTracks::default(),
        audio_track: None,
        loop_ab: None,
        range_done: false,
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
    lang::set(player.settings.language);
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
