//! kino — a pure-Rust video player.

mod clock;
mod osd;
mod pipeline;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kino_core::{Micros, VideoFrame};
use kino_render::Renderer;
use kino_render::ui::Painter;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, NamedKey};
use winit::window::{CursorIcon, Fullscreen, ResizeDirection, Window, WindowId};

use clock::Clock;
use osd::{Flash, Hit, Osd, View};
use pipeline::{Output, Pipeline};

const SEEK_STEP: Micros = 5_000_000;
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

struct Wake;

struct Player {
    path: PathBuf,
    mode: kino_video::Mode,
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
        self.seek_target = Some(to);
        self.ended = false;
        self.clock.reset_to(to);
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
                    Ok(Output::Error(e)) => {
                        log::error!("{e}");
                        self.error = Some(e);
                        continue;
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
            }
            // If the following frame is due too, this one is late: skip it.
            if !seeking
                && let Ok(Output::Frame { generation, frame: after }) = pipeline.frames.try_recv()
            {
                if generation == self.generation {
                    self.next = Some(after);
                    if self.next.as_ref().is_some_and(|n| n.pts <= now) {
                        continue;
                    }
                }
            }
            self.shown_pts = frame.pts;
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

    fn seek_by(&mut self, d: Micros) {
        let t = if self.seek_target.is_some() { self.shown_pts } else { self.clock.now() };
        self.seek_to(t + d);
        let s = d / 1_000_000;
        self.osd.flash(Flash::Text(if d >= 0 { format!("+{s} s") } else { format!("\u{2212}{} s", -s) }));
        self.osd.poke();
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
        match key {
            Key::Named(NamedKey::Space) => self.toggle_pause(),
            Key::Named(NamedKey::ArrowRight) => self.seek_by(SEEK_STEP),
            Key::Named(NamedKey::ArrowLeft) => self.seek_by(-SEEK_STEP),
            Key::Named(NamedKey::Home) => {
                self.seek_to(0);
                self.osd.poke();
            }
            Key::Named(NamedKey::ArrowUp) => self.volume_by(0.05),
            Key::Named(NamedKey::ArrowDown) => self.volume_by(-0.05),
            Key::Named(NamedKey::Escape) if self.window().fullscreen().is_some() => {
                self.window().set_fullscreen(None)
            }
            Key::Named(NamedKey::Escape) => event_loop.exit(),
            Key::Character(c) => match c.as_str() {
                "f" | "F" => self.toggle_fullscreen(),
                "m" | "M" => self.toggle_mute(),
                "q" | "Q" => event_loop.exit(),
                "l" | "L" => self.seek_by(10 * 1_000_000),
                "j" | "J" => self.seek_by(-10 * 1_000_000),
                "k" | "K" => self.toggle_pause(),
                d if d.len() == 1 && d.as_bytes()[0].is_ascii_digit() => {
                    // 0..9 jump to 0 %..90 %.
                    if let Some(total) = self.duration() {
                        let pct = (d.as_bytes()[0] - b'0') as i64;
                        self.seek_to(total * pct / 10);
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
        let hit = self.osd.hit(x, y);
        self.osd.poke();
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
            Hit::Back => self.seek_by(-SEEK_STEP * 2),
            Hit::Forward => self.seek_by(SEEK_STEP * 2),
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
        };
        self.osd.paint(&mut self.painter, &view);
    }
}

impl ApplicationHandler<Wake> for Player {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let proxy = self.proxy.clone();
        let mut audio_out = None;
        let open_audio = |a: &kino_core::StreamInfo| match kino_audio::AudioOutput::open(a.sample_rate) {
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
        let started = Pipeline::start(self.path.clone(), self.mode, open_audio, move || {
            let _ = proxy.send_event(Wake);
        });
        if let Some(o) = audio_out {
            self.clock.attach_audio(o);
        }
        let pipeline = match started {
            Ok(p) => p,
            Err(e) => {
                eprintln!("kino: {}: {e}", self.path.display());
                event_loop.exit();
                return;
            }
        };
        let (vw, vh) = (pipeline.info.video.width.max(320), pipeline.info.video.height.max(180));
        // Fit the video into 80 % of the screen, keeping its aspect ratio.
        let (mut w, mut h) = (vw as f64, vh as f64);
        if let Some(m) = event_loop.primary_monitor().or_else(|| event_loop.available_monitors().next()) {
            let s = m.size().to_logical::<f64>(m.scale_factor());
            let k = (s.width * 0.8 / w).min(s.height * 0.8 / h).min(1.0);
            (w, h) = (w * k, h * k);
        }
        let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let attrs = Window::default_attributes()
            .with_title(format!("{name} — kino"))
            .with_decorations(false)
            .with_transparent(false)
            .with_inner_size(LogicalSize::new(w, h))
            .with_min_inner_size(LogicalSize::new(240.0, 135.0));
        let window = match event_loop.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(e) => {
                eprintln!("kino: window: {e}");
                event_loop.exit();
                return;
            }
        };
        let size = window.inner_size();
        match Renderer::new(event_loop.owned_display_handle(), window.clone(), size.width, size.height) {
            Ok(r) => {
                let audio = pipeline
                    .info
                    .audio
                    .as_ref()
                    .map(|a| format!("{} {} Hz {} ch", a.codec, a.sample_rate, a.channels))
                    .unwrap_or_else(|| "no audio".into());
                log::info!(
                    "{}: {}x{} {} via {}, {}, GPU {}",
                    name,
                    pipeline.info.video.width,
                    pipeline.info.video.height,
                    pipeline.info.video.codec,
                    pipeline.info.decoder,
                    audio,
                    r.adapter_name()
                );
                let v = &pipeline.info.video;
                let engine = if pipeline.info.decoder.contains("vaapi") { "GPU" } else { "CPU" };
                self.subtitle = format!("{}\u{00d7}{}  \u{00b7}  {}  \u{00b7}  {engine}", v.width, v.height, v.codec);
                self.title = name.clone();
                self.renderer = Some(r);
            }
            Err(e) => {
                eprintln!("kino: GPU: {e}");
                event_loop.exit();
                return;
            }
        }
        self.window = Some(window);
        self.pipeline = Some(pipeline);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, _: Wake) {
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
                    self.volume_by(0.05 * steps.clamp(-3.0, 3.0));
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
    fn schedule(&mut self, event_loop: &ActiveEventLoop) {
        let video = self.pump();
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

fn usage() -> ! {
    eprintln!("usage: kino [--cpu | --gpu] <file>");
    eprintln!("keys: space/k pause, ←/→ 5 s, j/l 10 s, ↑/↓ or wheel volume, m mute, 0-9 jump, f or double-click fullscreen, q quit");
    std::process::exit(2);
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("kino=info,warn")).init();
    let mut mode = kino_video::Mode::Auto;
    let mut path = None;
    for a in std::env::args_os().skip(1) {
        match a.to_str() {
            Some("--cpu") => mode = kino_video::Mode::Cpu,
            Some("--gpu") => mode = kino_video::Mode::Gpu,
            Some("-h" | "--help") => usage(),
            _ => path = Some(PathBuf::from(a)),
        }
    }
    let Some(path) = path else { usage() };

    let event_loop = match EventLoop::<Wake>::with_user_event().build() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("kino: {e}");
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
    };
    if let Err(e) = event_loop.run_app(&mut player) {
        eprintln!("kino: {e}");
        std::process::exit(1);
    }
    // Stop decoding before the window goes away.
    player.pipeline = None;
    if player.error.is_some() {
        std::process::exit(1);
    }
}
