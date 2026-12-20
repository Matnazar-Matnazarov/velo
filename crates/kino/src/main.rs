//! kino — a pure-Rust video player.

mod clock;
mod pipeline;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kino_core::{Micros, VideoFrame};
use kino_render::Renderer;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, KeyEvent, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Fullscreen, Window, WindowId};

use clock::Clock;
use pipeline::{Output, Pipeline};

const SEEK_STEP: Micros = 5_000_000;
const DOUBLE_CLICK: Duration = Duration::from_millis(350);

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

    fn on_key(&mut self, event_loop: &ActiveEventLoop, key: &Key) {
        match key {
            Key::Named(NamedKey::Space) => {
                if self.ended {
                    self.seek_to(0);
                    self.clock.resume();
                } else {
                    self.clock.toggle();
                }
            }
            Key::Named(NamedKey::ArrowRight) => {
                let t = self.clock.now();
                self.seek_to(t + SEEK_STEP)
            }
            Key::Named(NamedKey::ArrowLeft) => {
                let t = self.clock.now();
                self.seek_to(t - SEEK_STEP)
            }
            Key::Named(NamedKey::Home) => self.seek_to(0),
            Key::Named(NamedKey::ArrowUp) => log::info!("volume {:.0} %", self.clock.change_volume(0.05) * 100.0),
            Key::Named(NamedKey::ArrowDown) => log::info!("volume {:.0} %", self.clock.change_volume(-0.05) * 100.0),
            Key::Named(NamedKey::Escape) if self.window().fullscreen().is_some() => {
                self.window().set_fullscreen(None)
            }
            Key::Named(NamedKey::Escape) => event_loop.exit(),
            Key::Character(c) => match c.as_str() {
                "f" | "F" => self.toggle_fullscreen(),
                "m" | "M" => log::info!("muted: {}", self.clock.toggle_mute()),
                "q" | "Q" => event_loop.exit(),
                d if d.len() == 1 && d.as_bytes()[0].is_ascii_digit() => {
                    // 0..9 jump to 0 %..90 %.
                    if let Some(total) = self.pipeline.as_ref().and_then(|p| p.info.duration) {
                        let pct = (d.as_bytes()[0] - b'0') as i64;
                        self.seek_to(total * pct / 10);
                    }
                }
                _ => {}
            },
            _ => {}
        }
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
            WindowEvent::RedrawRequested => {
                let window = self.window.clone().expect("window exists");
                if let Some(r) = &mut self.renderer
                    && !r.draw(|| window.pre_present_notify())
                {
                    window.request_redraw();
                }
            }
            WindowEvent::KeyboardInput { event: KeyEvent { logical_key, state: ElementState::Pressed, .. }, .. } => {
                self.on_key(event_loop, &logical_key);
                self.schedule(event_loop);
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } => {
                let now = Instant::now();
                if self.last_click.is_some_and(|t| now - t < DOUBLE_CLICK) {
                    self.last_click = None;
                    self.toggle_fullscreen();
                } else {
                    self.last_click = Some(now);
                }
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Right, .. } => {
                self.clock.toggle();
                self.schedule(event_loop);
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.schedule(event_loop);
    }
}

impl Player {
    fn schedule(&mut self, event_loop: &ActiveEventLoop) {
        match self.pump() {
            Some(at) => event_loop.set_control_flow(ControlFlow::WaitUntil(at)),
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }
}

fn usage() -> ! {
    eprintln!("usage: kino [--cpu | --gpu] <file>");
    eprintln!("keys: space pause, ←/→ seek 5 s, ↑/↓ volume, m mute, 0-9 jump, f fullscreen, q quit");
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
