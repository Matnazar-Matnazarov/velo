use super::*;

impl Player {
    /// Starts playing `path` in the existing window (or before it exists).
    /// The previous file's position is remembered first.
    pub(super) fn start_file(&mut self, path: PathBuf) -> Result<(), String> {
        let media = Media::open(&path)?;
        self.start_media(path, media)
    }

    /// The same with what is open already.
    fn start_media(&mut self, path: PathBuf, media: Media) -> Result<(), String> {
        self.remember_position();
        self.opening = None;
        (self.stalled, self.stalls) = (None, 0);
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
        let mut no_device = None;
        let proxy_of_sound = self.proxy.clone();
        let open_audio = |a: &velo_core::StreamInfo| match open_sound(a.sample_rate, a.channels, proxy_of_sound) {
            Ok(o) => {
                let sink = o.sink();
                audio_out = Some(o);
                Some(sink)
            }
            Err(e) => {
                log::warn!("no sound: {e}");
                no_device = Some(e.to_string());
                None
            }
        };
        // Where it was left, right away: not first the start and then a seek.
        let live = media.net.as_ref().is_some_and(|n| n.is_live());
        let from = library::Positions::load().get(&path).filter(|_| !live).unwrap_or(0);
        let mut pipeline = Pipeline::play(media, self.mode, from, open_audio, move || {
            if hungry.swap(false, Ordering::SeqCst) {
                let _ = proxy.send_event(Wake::Frames);
            }
        })?;
        pipeline.info.no_sound = pipeline.info.no_sound.take().or(no_device);
        if let Some(o) = audio_out {
            self.clock.attach_audio(o);
        }
        self.clock.report_to(pipeline.playhead.clone());
        let from = pipeline.from;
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
        (self.stepped, self.lost) = (false, false);
        self.meter = Meter::new();
        self.saved_at = Instant::now();
        self.decoder = pipeline.info.decoder;
        self.sound_tries = 0;
        self.audio_track = pipeline.info.audio.as_ref().map(|a| a.index);
        let fonts = &pipeline.info.fonts;
        let stream = match &pipeline.net {
            Some(velo_demux::Net::File(s)) if !fonts.is_empty() => Some(s.clone()),
            _ => None,
        };
        match stream {
            None => self.subs.open(&self.path, &pipeline.info.subtitle_tracks, fonts),
            Some(stream) => {
                self.subs.open(&self.path, &pipeline.info.subtitle_tracks, &[]);
                let (proxy, places, path) = (self.proxy.clone(), fonts.clone(), self.path.clone());
                in_background("velo-attached", move || {
                    let _ = proxy.send_event(Wake::Fonts(path, Media::load_fonts(&stream, &places)));
                });
            }
        }
        self.painter.forget_captions();
        // Shape and tone carry over to the next file; the rest is per video.
        self.file_turn = Turn::quarters((pipeline.info.video.rotation / 90) as u8);
        self.turn = Turn::default();
        self.view = velo_render::View {
            aspect: self.view.aspect,
            tone: self.view.tone,
            turn: self.file_turn,
            pixel_aspect: pipeline.info.video.pixel_aspect,
            ..Default::default()
        };
        self.playlist.open(&self.path);
        self.names = self.playlist.items().iter().map(|p| library::name(p)).collect();

        let name = library::name(&self.path);
        let v = &pipeline.info.video;
        let engine = if velo_video::on_gpu(pipeline.info.decoder) { "GPU" } else { "CPU" };
        let mut sub = format!("{}\u{00d7}{}  \u{00b7}  {}  \u{00b7}  {engine}", v.width, v.height, v.codec);
        if let (Some(i), n) = (self.playlist.at(), self.playlist.len())
            && n > 1
        {
            sub.push_str(&format!("  \u{00b7}  {} / {n}", i + 1));
        }
        self.subtitle = sub;
        self.title = name.clone();
        let address = velo_demux::address(&self.path);
        self.url = address.map_or_else(|| desktop::file_url(&self.path), |u| u.to_string());
        if let Some(w) = &self.window {
            w.set_title(&format!("{name} \u{2014} velo"));
        }
        self.pipeline = Some(pipeline);
        if from > 0 {
            self.land_at(from);
        }
        self.welcome = None;
        library::Recent::touch(&self.path);
        if self.window.is_some() {
            self.greet();
            self.publish(true);
        }
        Ok(())
    }

    /// The sound device is gone, as when headphones are pulled out: goes on
    /// with the one that is there now, or silently until there is one.
    pub(super) fn reopen_sound(&mut self) {
        // A sound server that starts again takes a moment.
        const TRIES: u32 = 20;
        if self.clock.is_heard() {
            // It was about a file that is closed by now.
            return;
        }
        let (Some(p), Some(stream)) = (&mut self.pipeline, self.audio_track) else { return };
        let track = p.info.audio_tracks.iter().find(|a| a.index == stream);
        let (rate, channels) = track.map_or((48_000, 2), |a| (a.sample_rate, a.channels));
        match open_sound(rate, channels, self.proxy.clone()) {
            Ok(o) => {
                p.set_sink(Some(o.sink()));
                if let Err(e) = p.set_audio(stream) {
                    log::warn!("no sound: {e}");
                }
                self.clock.attach_audio(o);
                self.sound_tries = 0;
                if !self.ended {
                    self.seek_to(self.shown_pts);
                }
            }
            Err(e) => {
                log::warn!("no sound: {e}");
                if self.sound_tries == 0 {
                    p.set_sink(None);
                    self.clock.detach_audio();
                    self.osd.flash(Flash::Text(fill(t().no_sound, &[&e])));
                }
                self.sound_tries += 1;
                if self.sound_tries < TRIES {
                    let proxy = self.proxy.clone();
                    let _ = std::thread::Builder::new().name("velo-sound".into()).stack_size(64 << 10).spawn(move || {
                        std::thread::sleep(Duration::from_secs(1));
                        let _ = proxy.send_event(Wake::SoundLost);
                    });
                }
            }
        }
    }

    /// Opens `path` here; on failure shows the start screen with the reason.
    pub(super) fn open_here(&mut self, path: PathBuf) {
        self.remember_position();
        self.advancing = None;
        self.failures = 0;
        if velo_demux::address(&path).is_some() {
            return self.ask_for(path);
        }
        if let Err(e) = self.start_file(path.clone()) {
            let name = library::name(&path);
            log::warn!("{}: {e}", path.display());
            self.show_welcome(Some(fill(t().cannot_open, &[&name, &e])));
        }
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }

    /// Opens an address. The start screen is shown until the server has
    /// answered; `Wake::Loaded` tells what it said.
    pub(super) fn ask_for(&mut self, path: PathBuf) {
        self.show_welcome(None);
        self.asked += 1;
        self.opening = Some(self.asked);
        if let Some(w) = &mut self.welcome {
            w.opening = Some((library::name(&path), Instant::now()));
        }
        let (proxy, number) = (self.proxy.clone(), self.asked);
        in_background("velo-open", move || {
            let media = Media::open(&path);
            let _ = proxy.send_event(Wake::Loaded(number, path, media));
        });
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }

    pub(super) fn on_loaded(&mut self, number: u64, path: PathBuf, media: Result<Media, String>) {
        if self.opening != Some(number) {
            // Something else has been opened in the meantime.
            return;
        }
        let first = self.asked == 1 && self.names.is_empty();
        let name = library::name(&path);
        if let Err(e) = media.and_then(|m| self.start_media(path, m)) {
            self.show_welcome(Some(fill(t().cannot_open, &[&name, &e])));
        } else if let (true, Some(p), Some(w)) = (first, &self.pipeline, &self.window)
            && !self.tiled
            && !w.is_maximized()
            && w.fullscreen().is_none()
        {
            let _ = w.request_inner_size(fitting(p.info.video.display_size(), w.current_monitor()));
        }
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }

    /// Opens what is on the clipboard, if that is an address or a file.
    pub(super) fn paste(&mut self) {
        let proxy = self.proxy.clone();
        in_background("velo-paste", move || {
            let text = desktop::clipboard_text().unwrap_or_default();
            let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
            let path = velo_demux::address(line.as_ref()).map(|_| PathBuf::from(line));
            let path = path.or_else(|| desktop::file_path(line));
            let path = path.or_else(|| Some(PathBuf::from(line)).filter(|p| p.is_absolute() && p.is_file()));
            let _ = proxy.send_event(match path {
                Some(p) => Wake::Opened(vec![p], false),
                None => Wake::NoAddress,
            });
        });
    }

    pub(super) fn show_welcome(&mut self, error: Option<String>) {
        self.pipeline = None;
        self.opening = None;
        self.stalled = None;
        self.osd.close_panels();
        self.painter.forget_captions();
        if let Some(r) = &mut self.renderer {
            r.forget_video();
        }
        self.title.clear();
        self.subtitle.clear();
        let positions = library::Positions::load();
        let recent = library::Recent::load()
            .existing(welcome::MAX)
            .into_iter()
            .map(|path| welcome::Entry { resume: positions.get(&path), path })
            .collect();
        self.welcome = Some(welcome::Welcome { recent, error, ..Default::default() });
        if let Some(w) = &self.window {
            w.set_title("Velo");
            w.set_cursor_visible(true);
        }
    }

    /// Shows the system file chooser; the answer arrives as `Wake::Opened`.
    pub(super) fn pick_files(&mut self, new_windows: bool) {
        if let Some(w) = &mut self.welcome {
            if w.picking {
                return;
            }
            w.picking = true;
        }
        let proxy = self.proxy.clone();
        desktop::pick_videos(move |files| drop(proxy.send_event(Wake::Opened(files, new_windows))));
    }

    pub(super) fn on_opened(&mut self, files: Vec<PathBuf>, new_windows: bool) {
        if let Some(w) = &mut self.welcome {
            w.picking = false;
        }
        let (subs, videos): (Vec<_>, Vec<_>) = files
            .into_iter()
            .partition(|p| velo_subs::is_subtitle(p));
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

    pub(super) fn load_subtitles(&mut self, path: &std::path::Path) {
        let text = match self.subs.load(path) {
            Some(name) => fill(t().subtitle, &[&name]),
            None => t().subtitle_unreadable.into(),
        };
        self.osd.flash(Flash::Text(text));
    }

    pub(super) fn remember_position(&mut self) {
        if self.pipeline.is_some() && self.started {
            let d = self.duration();
            let pos = match self.ended {
                // There is no way back in a broadcast.
                _ if self.is_live() => 0,
                true => d.unwrap_or(0),
                false => self.shown_pts,
            };
            library::Positions::save(&self.path, pos, d);
        }
    }

    /// Says that the video goes on where it was left, or why it has no sound.
    pub(super) fn greet(&mut self) {
        if let Some(at) = self.pipeline.as_ref().map(|p| p.from).filter(|&at| at > 0) {
            self.osd.flash(Flash::Text(fill(t().resuming, &[&ui::format_time(at)])));
            self.osd.poke();
        }
        // Silence without a reason looks like a broken player.
        if let Some(e) = self.pipeline.as_ref().and_then(|p| p.info.no_sound.as_ref()) {
            self.osd.flash(Flash::Text(fill(t().no_sound, &[e])));
            self.osd.poke();
        }
    }

    /// Plays the next (`1`) or previous (`-1`) video, passing over files that
    /// cannot be opened. Past the last one it wraps when `wrap` is set.
    pub(super) fn advance(&mut self, dir: isize, wrap: bool) -> bool {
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
            let name = library::name(&path);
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

    pub(super) fn step_playlist(&mut self, dir: isize) -> bool {
        self.failures = 0;
        let moved = self.advance(dir, self.settings.repeat == Repeat::All);
        if moved && self.seek_target.is_none() {
            // Unless resuming already says something.
            self.osd.flash(Flash::Text(self.title.clone()));
        }
        self.osd.poke();
        moved
    }

    /// The video has finished, or playback has reached B: the end of an A-B
    /// range counts as the end of the video, so the repeat mode decides what
    /// follows. Going on to another video drops the range.
    pub(super) fn on_end(&mut self) {
        match self.playlist.after_end(self.settings.repeat) {
            After::Replay => self.seek_to(self.range_start()),
            After::Play(_) => {
                self.advance(1, self.settings.repeat == Repeat::All);
            }
            After::Stop => self.osd.poke(),
        }
    }

    /// The file opened but not one picture could be decoded.
    pub(super) fn on_broken(&mut self, e: String) {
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

    pub(super) fn set_repeat(&mut self, r: Repeat) {
        self.settings.repeat = r;
        self.settings.save();
        self.osd.flash(Flash::Text(r.describe().into()));
        self.osd.poke();
    }

    pub(super) fn set_shuffle(&mut self, on: bool) {
        self.settings.shuffle = on;
        self.settings.save();
        self.playlist.set_shuffle(on);
        self.osd.flash(Flash::Text(if on { t().shuffle_on } else { t().shuffle_off }.into()));
        self.osd.poke();
    }
}

/// Does what may take long without anybody waiting for it.
fn in_background(name: &str, work: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(work) {
        log::warn!("{name}: {e}");
    }
}

/// The size of a window for a video of this size: at most 80 % of the screen,
/// in the shape of the video.
pub(super) fn fitting((w, h): (f64, f64), monitor: Option<MonitorHandle>) -> LogicalSize<f64> {
    let (w, h) = (w.max(320.0), h.max(180.0));
    let k = monitor.map_or(1.0, |m| {
        let s = m.size().to_logical::<f64>(m.scale_factor());
        (s.width * 0.8 / w).min(s.height * 0.8 / h).min(1.0)
    });
    LogicalSize::new(w * k, h * k)
}

/// Starts another Velo window (a separate process, so windows never stall
/// each other), optionally opening `file`.
pub fn spawn_window(file: Option<&std::path::Path>) {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("velo"));
    let mut cmd = std::process::Command::new(exe);
    if let Some(f) = file {
        cmd.arg(f);
    }
    match cmd.stdin(std::process::Stdio::null()).spawn() {
        Ok(mut child) => {
            // Somebody has to take note of its end, or it stays in the list of
            // processes as long as this window is open.
            let wait = move || drop(child.wait());
            let _ = std::thread::Builder::new().name("velo-window".into()).stack_size(64 << 10).spawn(wait);
        }
        Err(e) => log::warn!("new window: {e}"),
    }
}

/// Opens the sound device, which asks for another one when it is gone.
pub(super) fn open_sound(
    rate: u32,
    channels: u16,
    proxy: EventLoopProxy<Wake>,
) -> velo_core::Result<velo_audio::AudioOutput> {
    velo_audio::AudioOutput::open(rate, channels, move || {
        let _ = proxy.send_event(Wake::SoundLost);
    })
}
