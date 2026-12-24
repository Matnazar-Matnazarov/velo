use super::*;

impl Player {
    pub(super) fn toggle_fullscreen(&self) {
        let w = self.window();
        w.set_fullscreen(if w.fullscreen().is_some() { None } else { Some(Fullscreen::Borderless(None)) });
    }

    pub(super) fn volume_by(&mut self, d: f32) {
        let v = self.clock.change_volume(d);
        self.osd.flash(Flash::Level(if v > 0.0 { Icon::VolumeHigh } else { Icon::VolumeNone }, v));
    }

    pub(super) fn toggle_mute(&mut self) {
        let m = self.clock.toggle_mute();
        let v = self.clock.volume();
        self.osd.flash(if m { Flash::Text(t().muted.into()) } else { Flash::Level(Icon::VolumeHigh, v) });
    }

    /// Edge of the undecorated window under the pointer, for resizing.
    pub(super) fn edge_at(&self, (x, y): (f32, f32)) -> Option<ResizeDirection> {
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

    pub(super) fn on_key(&mut self, event_loop: &ActiveEventLoop, key: &Key) {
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
        if let Some(m) = self.osd.menu {
            match key {
                Key::Named(NamedKey::ArrowDown) => return self.osd.step_menu(true),
                Key::Named(NamedKey::ArrowUp) => return self.osd.step_menu(false),
                Key::Named(NamedKey::Enter | NamedKey::Space) => {
                    if let Some(d) = m.chosen.and_then(Osd::menu_item) {
                        self.do_menu(event_loop, d);
                    }
                    return;
                }
                // Any other key does what it always does.
                Key::Named(NamedKey::Escape) => {}
                _ => drop(self.osd.close_panels()),
            }
        }
        match key {
            Key::Named(NamedKey::ContextMenu) => {
                let (w, h) = self.logical_size();
                self.osd.open_menu(self.osd.pointer.unwrap_or((w / 2.0, h / 2.0)));
                self.osd.poke();
            }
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

    pub(super) fn on_pointer_move(&mut self, x: f32, y: f32) {
        self.osd.pointer = Some((x, y));
        let (size, edge) = (self.logical_size(), self.edge_at((x, y)));
        if let Some(w) = &mut self.welcome {
            let hit = w.hit(x, y, size, self.osd.window_buttons);
            w.hover = Some(hit);
            let icon = match (edge, hit) {
                (Some(d), _) => CursorIcon::from(d),
                (None, welcome::Hit::Background) => CursorIcon::Default,
                _ => CursorIcon::Pointer,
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
        if self.osd.sliding.is_some() {
            self.slide(x);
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
            None if self.osd.hover.is_button() => CursorIcon::Pointer,
            None => CursorIcon::Default,
        };
        self.window().set_cursor(icon);
    }

    pub(super) fn on_press(&mut self, event_loop: &ActiveEventLoop) {
        let Some((x, y)) = self.osd.pointer else { return };
        if let Some(d) = self.edge_at((x, y)) {
            let _ = self.window().drag_resize_window(d);
            return;
        }
        if let Some(w) = &self.welcome {
            match w.hit(x, y, self.logical_size(), self.osd.window_buttons) {
                welcome::Hit::Open => self.pick_files(false),
                welcome::Hit::Recent(i) => {
                    let path = w.recent.get(i).map(|e| e.path.clone());
                    if let Some(p) = path {
                        self.open_here(p);
                    }
                }
                welcome::Hit::Close => event_loop.exit(),
                welcome::Hit::Minimize => self.window().set_minimized(true),
                welcome::Hit::Maximize => self.toggle_maximized(),
                welcome::Hit::Background => {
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
            Hit::Menu(i) => {
                if let Some(d) = Osd::menu_item(i) {
                    self.do_menu(event_loop, d);
                }
            }
            Hit::Slider(id) => {
                self.osd.sliding = Some(id);
                self.slide(x);
            }
            Hit::Speed => self.osd.toggle_tab(tab::PLAYBACK),
            Hit::Subtitles => self.osd.toggle_tab(tab::SUBTITLES),
            Hit::Length => {
                self.settings.remaining = !self.settings.remaining;
                self.settings.save();
            }
            Hit::Minimize => self.window().set_minimized(true),
            Hit::Maximize => self.toggle_maximized(),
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
                    if hit == Hit::Video {
                        self.toggle_fullscreen();
                        self.clock.toggle();
                    } else {
                        self.toggle_maximized();
                    }
                } else {
                    self.last_click = Some(now);
                    self.press = Some(Press { hit, at: (x, y) });
                }
            }
            Hit::None => {}
        }
    }

    pub(super) fn on_right_press(&mut self) {
        let Some(at) = self.osd.pointer else { return };
        if self.welcome.is_some() || self.osd.menu.is_some() {
            self.osd.close_panels();
            return;
        }
        self.osd.open_menu(at);
        self.osd.poke();
    }

    fn do_menu(&mut self, event_loop: &ActiveEventLoop, d: Do) {
        self.osd.close_panels();
        match d {
            Do::Open => self.pick_files(false),
            Do::NewWindow => spawn_window(None),
            Do::Tab(tab) => self.osd.toggle_tab(tab),
            Do::List => self.osd.toggle_list(self.playlist.at(), self.playlist.len()),
            Do::Range => self.mark_loop(),
            Do::Shot => self.screenshot(),
            Do::Fullscreen => self.toggle_fullscreen(),
            Do::Info => self.info_on = !self.info_on,
            Do::Keys => self.osd.toggle_help(),
            Do::Quit => event_loop.exit(),
        }
    }

    /// Whether to offer minimizing and maximizing: tiling compositors have
    /// no use for either, and in fullscreen there is a button to leave it.
    pub(super) fn window_buttons(&self) -> bool {
        !self.tiled && self.window.as_ref().is_some_and(|w| w.fullscreen().is_none())
    }

    fn toggle_maximized(&self) {
        let w = self.window();
        w.set_maximized(!w.is_maximized());
    }

    pub(super) fn on_release(&mut self) {
        if self.osd.scrubbing {
            self.osd.scrubbing = false;
            if let Some((x, _)) = self.osd.pointer {
                self.scrub(x, true);
            }
        }
        self.osd.adjusting_volume = false;
        self.osd.sliding = None;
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

    pub(super) fn on_mpris(&mut self, event_loop: &ActiveEventLoop, cmd: mpris::Cmd) {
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
}

/// Whether windows are laid out by the compositor (`XDG_CURRENT_DESKTOP`).
pub(super) fn is_tiling(desktop: &str) -> bool {
    const TILING: [&str; 9] = ["niri", "sway", "hyprland", "river", "i3", "bspwm", "dwl", "qtile", "awesome"];
    desktop.split(':').any(|d| TILING.iter().any(|t| d.eq_ignore_ascii_case(t)))
}

#[cfg(test)]
mod tests {
    #[test]
    fn tiling_desktops() {
        assert!(super::is_tiling("niri") && super::is_tiling("sway:wlroots") && super::is_tiling("Hyprland"));
        assert!(!super::is_tiling("ubuntu:GNOME") && !super::is_tiling("KDE") && !super::is_tiling(""));
    }
}
