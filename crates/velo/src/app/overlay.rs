use super::*;

impl Player {
    pub(super) fn screenshot(&mut self) {
        let proxy = self.proxy.clone();
        match self.renderer.as_mut().and_then(Renderer::capture) {
            Some(s) => shot::save(s, &self.path, self.shown_pts, move |r| drop(proxy.send_event(Wake::Shot(r)))),
            None => self.osd.flash(Flash::Text(t().shot_failed.into())),
        }
    }

    /// Works out where everything is.
    pub(super) fn arrange(&mut self) -> Vec<Row> {
        let rows = if self.osd.settings_open { self.rows(self.osd.tab) } else { Vec::new() };
        let long = self.duration().is_some_and(|d| d >= 3_600_000_000);
        self.osd.window_buttons = self.window_buttons();
        self.osd.arrange(self.logical_size(), long, self.names.len(), &rows);
        self.fill_menu();
        rows
    }

    pub(super) fn paint_overlay(&mut self) {
        let window = self.window.clone().expect("window exists");
        let (size, fullscreen) = (self.logical_size(), window.fullscreen().is_some());
        self.painter.clear();
        self.painter.scale = window.scale_factor() as f32;
        if self.welcome.is_some() {
            let covers = self.covers();
            let buttons = self.window_buttons();
            if let Some(w) = &self.welcome {
                w.paint(&mut self.painter, size, &covers, buttons, window.is_maximized());
            }
            return;
        }
        self.subs.come_to(self.shown_pts);
        // Most of the time there is only the picture: nothing to work out.
        if !self.osd.visible() && !self.info_on && self.stalled.is_none() && !self.subs.any(self.shown_pts) {
            return;
        }
        let rows = self.arrange();
        let covers = self.covers();
        let strip = self.strip();
        let peek = self.peek();
        let pixels = window.inner_size();
        let screen = velo_subs::Screen {
            window: (pixels.width as f32, pixels.height as f32),
            video: self.renderer.as_ref().map_or([0.0; 4], |r| r.picture_at(&self.view)),
            source: self.pipeline.as_ref().map_or((0, 0), |p| (p.info.video.width, p.info.video.height)),
            scale: self.painter.scale,
            size: self.settings.sub_size as f32 / 100.0,
            boxed: self.settings.sub_box,
        };
        let view = View {
            size,
            position: self.shown_pts,
            duration: self.duration(),
            paused: self.clock.paused() || self.ended,
            volume: self.clock.volume(),
            muted: self.clock.muted(),
            live: self.is_live(),
            remaining: self.settings.remaining,
            fullscreen,
            maximized: window.is_maximized(),
            skip: self.settings.seek_short,
            subtitles_on: self.subs.selected().is_some(),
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
            turn: self.turn,
            chapters: self.pipeline.as_ref().map_or(&[], |p| &p.info.chapters),
            loop_ab: self.loop_ab,
            info: self.info(),
            speed: self.clock.speed(),
            // Shorter ones are not worth a word.
            waits: self.stalled.map(|t| t.elapsed().as_secs_f32()).filter(|t| *t > 0.3),
        };
        let (subs, at) = (&mut self.subs, self.shown_pts);
        self.osd.paint(&mut self.painter, &view, |p, lift| {
            ui::paint_captions(p, &subs.show(at, &screen, lift * screen.scale));
        });
    }

    /// The videos whose covers are in view: recent ones on the start screen,
    /// else those of the open playlist.
    fn covered(&self) -> Vec<PathBuf> {
        match &self.welcome {
            Some(w) => w.visible(self.logical_size()).iter().map(|e| e.path.clone()).collect(),
            None => self.playlist.items().get(self.osd.visible_items()).unwrap_or_default().to_vec(),
        }
    }

    /// What is known about them.
    pub(super) fn covers(&mut self) -> Vec<Cover> {
        self.covered()
            .into_iter()
            .map(|p| {
                let facts = self.shelf.facts(&p);
                let key = Thumb::Cover(p);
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
    pub(super) fn strip_keys(&self) -> Option<[Thumb; STRIP]> {
        let Some((a, Some(b))) = self.loop_ab.filter(|_| self.osd.marking.is_none()) else { return None };
        Some(ui::strip_times((a, b)).map(|at| Thumb::Frame(self.path.clone(), at)))
    }

    pub(super) fn strip(&mut self) -> [Option<usize>; STRIP] {
        self.strip_keys().map_or([None; STRIP], |keys| keys.map(|k| self.shelf.get(&k)))
    }

    /// Picture wanted for the place on the seek bar under the pointer.
    pub(super) fn peek_key(&self) -> Option<Thumb> {
        Some(Thumb::Peek(self.path.clone(), self.osd.peeked(self.duration()?)?))
    }

    /// The nearest one there is, so that something shows while it is made.
    pub(super) fn peek(&mut self) -> Option<(usize, f32)> {
        let Some(Thumb::Peek(_, at)) = self.peek_key() else { return None };
        let (w, h) = self.pipeline.as_ref()?.info.video.display_size();
        let within = 6 * ui::peek_step(self.duration()?);
        let tile = self.shelf.nearest(&self.path, at, within)?;
        Some((tile, (w / h.max(1.0)) as f32))
    }

    /// The playlist item under the pointer.
    pub(super) fn previewed_item(&self) -> Option<usize> {
        match self.osd.hover {
            Hit::Item(i) if self.osd.list_open && i < self.playlist.len() => Some(i),
            _ => None,
        }
    }

    /// Asks for the pictures the controls need and do not have yet.
    pub(super) fn order_thumbs(&mut self) {
        let covers = self.covered().into_iter().map(Thumb::Cover);
        let frames = self.strip_keys().into_iter().flatten();
        let mut wanted: Vec<Thumb> = self.peek_key().into_iter().chain(covers).chain(frames).collect();
        // Whole videos would be loaded for the pictures of those on servers.
        wanted.retain(|k| self.shelf.missing(k) && velo_demux::address(k.video()).is_none());
        self.thumbs.want(wanted);
        let video = self.previewed_item().and_then(|i| self.playlist.items().get(i));
        let video = video.filter(|v| velo_demux::address(v).is_none());
        if self.thumbs.play(video.map(PathBuf::as_path)) {
            self.preview = None;
        }
    }

    pub(super) fn on_made(&mut self, m: Made) {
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
