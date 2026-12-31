//! The player window: its state, the event loop and what drives playback.
//!
//! `Player` holds everything; what it does is split by subject over the
//! submodules.

mod context;
mod files;
mod graphics;
mod input;
mod keys;
mod options;
mod overlay;
mod playback;
mod touch;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use velo_core::{Micros, VideoFrame};
use velo_render::ui::{Icon, Painter};
use velo_render::{Aspect, Renderer, Turn};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::monitor::MonitorHandle;
use winit::window::{CursorIcon, Fullscreen, ResizeDirection, Window, WindowId};

use crate::clock::Clock;
use crate::lang::{Lang, fill, t};
use crate::ui::{self, Cover, Do, Flash, Hit, Item, Kind, Osd, Row, STRIP, Setting, View, tab, welcome};
use crate::{desktop, lang, library, shot, tracks};
use crate::pipeline::{Media, Output, Pipeline};
use crate::playlist::{After, Playlist, Repeat};
use crate::settings::{LONG_STEPS, SHORT_STEPS, SUB_SIZES, SeekMode, Settings, VOLUME_STEPS};
use crate::thumbs::{Key as Thumb, Made, Shelf, Thumbs};
use crate::tracks::SubTracks;

/// A seek may take this long before Auto mode lands on a keyframe instead.
const SEEK_BUDGET_MS: f64 = 350.0;
/// Speeds that [ and ] step through.
const SPEEDS: [f64; 9] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0, 3.0];
/// The ones offered in the settings panel.
const SPEED_CHOICES: [f64; 8] = [0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0, 3.0];
const ASPECTS: [Aspect; 5] =
    [Aspect::Fit, Aspect::Fill, Aspect::Stretch, Aspect::Ratio(16.0 / 9.0), Aspect::Ratio(4.0 / 3.0)];
/// Shortest A-B range.
const MIN_RANGE: Micros = 200_000;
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

pub use files::spawn_window;

/// A left-button press that has not been released yet.
struct Press {
    hit: Hit,
    at: (f32, f32),
}

/// Wakes the UI: the decoder has frames, or a media-key/D-Bus command came in.
pub enum Wake {
    Frames,
    Media(desktop::Cmd),
    /// Files picked in the "open" dialog; `true` = each in a new window.
    Opened(Vec<PathBuf>, bool),
    /// A screenshot was written, or why not.
    Shot(Result<shot::Saved, String>),
    /// A cover, a frame of the A-B range or a picture of a preview.
    Made(Made),
    /// What a server said when it was asked for a video.
    Loaded(u64, PathBuf, Result<Media, String>),
    /// The fonts within a video on a server.
    Fonts(PathBuf, Vec<Arc<[u8]>>),
    /// The clipboard has nothing that could be opened.
    NoAddress,
    /// The sound device is gone.
    SoundLost,
    /// It is time to try for another graphics device.
    Graphics,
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
    fingers: touch::Fingers,
    /// Where playback was when a finger began to seek.
    swiped_from: Option<Micros>,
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
    media: Option<desktop::MediaControls>,
    media_at: Instant,
    url: String,
    /// The compositor lays out the windows itself.
    tiled: bool,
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
    /// Servers are asked in the background: how often one has been, and which
    /// answer is waited for.
    asked: u64,
    opening: Option<u64>,
    /// Playback stands still until more has come over the network.
    stalled: Option<Instant>,
    /// How often it has since the video was opened.
    stalls: u64,
    /// When the dots that show it move again.
    dots_at: Instant,
    subs: SubTracks,
    /// Stream index of the audio track playing.
    audio_track: Option<usize>,
    /// Failed attempts to find another sound device after one was lost.
    sound_tries: u32,
    /// The same for the graphics device.
    graphics_tries: u32,
    /// Loop points: start, and end once it is set.
    loop_ab: Option<(Micros, Option<Micros>)>,
    /// Playback stopped at the end of the A-B range; playing on starts at A.
    range_done: bool,
    /// Placement and tone of the picture.
    view: velo_render::View,
    /// Turn the file itself asks for, and what the user did after it.
    file_turn: Turn,
    turn: Turn,
    /// Show one more picture although playback is paused.
    stepping: bool,
    /// Pictures were stepped through, so sound has to catch up on resume.
    stepped: bool,
    /// The network is gone for good, as far as anyone can tell.
    lost: bool,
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
    inhibitor: desktop::Inhibitor,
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

/// Opens the window and plays `path` (or shows the start screen when it is
/// empty) until the user is done.
pub fn run(event_loop: EventLoop<Wake>, path: PathBuf, mode: velo_video::Mode) {
    let mut player = Player::new(&event_loop, path, mode);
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

impl Player {
    fn new(event_loop: &EventLoop<Wake>, path: PathBuf, mode: velo_video::Mode) -> Self {
        let mut player = Self {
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
            fingers: touch::Fingers::new(),
            swiped_from: None,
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
            media: None,
            media_at: Instant::now(),
            url: String::new(),
            tiled: desktop::tiles_windows(),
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
            asked: 0,
            opening: None,
            stalled: None,
            stalls: 0,
            dots_at: Instant::now(),
            subs: SubTracks::new(desktop::fonts()),
            audio_track: None,
            sound_tries: 0,
            graphics_tries: 0,
            loop_ab: None,
            range_done: false,
            view: velo_render::View::default(),
            file_turn: Turn::default(),
            turn: Turn::default(),
            stepping: false,
            stepped: false,
            lost: false,
            panning: false,
            frame_time: DEFAULT_FRAME,
            last_pts: None,
            run: (0, 0),
            finish_at: None,
            hungry: Arc::default(),
            inhibitor: desktop::Inhibitor::new(),
            info_on: false,
            decoder: "",
            meter: Meter::new(),
            saved_at: Instant::now(),
            log_stats: std::env::var_os("VELO_STATS").is_some(),
        };
        lang::set(player.settings.language);
        player.playlist.set_shuffle(player.settings.shuffle);
        player
    }
}

impl ApplicationHandler<Wake> for Player {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let path = self.path.clone();
        let mut failed = None;
        let remote = velo_demux::address(&path).is_some();
        if !path.as_os_str().is_empty()
            && !remote
            && let Err(e) = self.start_file(path.clone())
        {
            eprintln!("velo: {}: {e}", path.display());
            let name = library::name(&path);
            failed = Some(fill(t().cannot_open, &[&name, &e]));
        }
        let size = self.pipeline.as_ref().map_or((960.0, 600.0), |p| p.info.video.display_size());
        let monitor = event_loop.primary_monitor().or_else(|| event_loop.available_monitors().next());
        if let Some(largest) = event_loop.available_monitors().map(|m| m.size().height.min(m.size().width)).max() {
            velo_demux::set_screen(largest);
        }
        let title = if self.pipeline.is_some() { format!("{} \u{2014} velo", self.title) } else { "Velo".into() };
        let attrs = Window::default_attributes()
            .with_title(title)
            .with_decorations(false)
            .with_transparent(false)
            .with_inner_size(files::fitting(size, monitor))
            .with_min_inner_size(LogicalSize::new(240.0, 135.0));
        let window = match event_loop.create_window(desktop::dress(attrs)) {
            Ok(w) => Arc::new(w),
            Err(e) => {
                eprintln!("velo: window: {e}");
                event_loop.exit();
                return;
            }
        };
        match self.start_graphics(event_loop, &window) {
            Ok(()) => {
                if let (Some(p), Some(r)) = (&self.pipeline, &self.renderer) {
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
            }
            Err(e) => {
                eprintln!("velo: GPU: {e}");
                event_loop.exit();
                return;
            }
        }
        let proxy = self.proxy.clone();
        let initial = desktop::State {
            title: self.title.clone(),
            url: self.url.clone(),
            length: self.pipeline.as_ref().and_then(|p| p.info.duration).unwrap_or(0),
            volume: self.settings.volume as f64,
            repeat: self.settings.repeat,
            shuffle: self.settings.shuffle,
            ..Default::default()
        };
        self.media = desktop::MediaControls::start(&window, move |c| drop(proxy.send_event(Wake::Media(c))), initial);
        self.window = Some(window);
        self.osd.window_buttons = self.window_buttons();
        if self.pipeline.is_some() {
            self.greet();
        } else if remote {
            self.ask_for(path);
        } else {
            self.show_welcome(failed);
        }
    }

    // `about_to_wait` follows every batch of events and does the scheduling.
    fn user_event(&mut self, event_loop: &ActiveEventLoop, w: Wake) {
        match w {
            Wake::Media(cmd) => {
                self.on_media(event_loop, cmd);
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
                        fill(if s.copied { t().shot_copied } else { t().shot_saved }, &[&desktop::short_path(dir)])
                    }
                    Err(e) => fill(t().shot_unsaved, &[&e]),
                };
                self.osd.flash(Flash::Text(text));
            }
            Wake::Made(m) => self.on_made(m),
            Wake::SoundLost => {
                self.reopen_sound();
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
            Wake::Loaded(number, path, media) => self.on_loaded(number, path, media),
            Wake::Fonts(path, fonts) => {
                if path == self.path {
                    self.subs.attach(fonts);
                }
            }
            Wake::NoAddress => match &mut self.welcome {
                Some(w) => w.error = Some(t().no_address.into()),
                None => self.osd.flash(Flash::Text(t().no_address.into())),
            },
            Wake::Graphics => self.renew_graphics(event_loop),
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
                self.arrange();
                self.window().request_redraw();
            }
            WindowEvent::ScaleFactorChanged { .. } => self.window().request_redraw(),
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::DroppedFile(path)
                if velo_subs::is_subtitle(&path) =>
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
                    if r.is_lost() {
                        self.renew_graphics(event_loop);
                    } else {
                        window.request_redraw();
                    }
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                let key = keys::latin(event.logical_key, event.physical_key, self.modifiers.shift_key());
                if event.repeat && !keys::repeats(&key) {
                    return;
                }
                self.on_key(event_loop, &key);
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
                self.on_right_press();
                self.window().request_redraw();
            }
            WindowEvent::Touch(t) => {
                self.on_touch(event_loop, t);
                self.window().request_redraw();
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let steps = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(p) => (p.y / 40.0) as f32,
                };
                if steps != 0.0 && self.osd.menu.is_some() {
                    self.osd.scroll_menu(if steps > 0.0 { -2 } else { 2 });
                    self.window().request_redraw();
                } else if steps != 0.0 && self.osd.over_list() {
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
        self.mind_fingers(event_loop);
        self.schedule(event_loop);
    }
}

impl Player {
    fn window(&self) -> &Window {
        self.window.as_ref().expect("window exists while running")
    }

    fn logical_size(&self) -> (f32, f32) {
        let w = self.window();
        let s = w.inner_size().to_logical::<f32>(w.scale_factor());
        (s.width, s.height)
    }

    /// Sends state to MPRIS: at once when `now`, else at most twice a second.
    fn publish(&mut self, now: bool) {
        if self.media.is_none() || (!now && self.media_at.elapsed() < Duration::from_millis(500)) {
            return;
        }
        self.media_at = Instant::now();
        let s = desktop::State {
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
        if let Some(m) = &mut self.media {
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
        // The dots that say so move while something is waited for.
        let waits = self.stalled.is_some() || self.opening.is_some();
        let turn = waits && Instant::now() >= self.dots_at;
        if turn {
            self.dots_at = Instant::now() + Duration::from_millis(50);
        }
        let dots = waits.then_some(self.dots_at);
        if redraw || turn {
            window.request_redraw();
        }
        let hide = self.osd.hide_pointer();
        if hide != self.pointer_hidden {
            self.pointer_hidden = hide;
            window.set_cursor_visible(!hide);
        }
        match [video, ui, dots, self.fingers.deadline()].into_iter().flatten().min() {
            Some(at) => event_loop.set_control_flow(ControlFlow::WaitUntil(at)),
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }
}
