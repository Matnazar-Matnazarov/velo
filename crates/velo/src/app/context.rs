//! What the menu of the right mouse button offers, and doing it.

use super::*;

impl Player {
    pub(super) fn open_menu(&mut self, at: (f32, f32)) {
        self.osd.open_menu(at);
        self.osd.poke();
        self.fill_menu();
    }

    /// Brings the open menu up to date.
    pub(super) fn fill_menu(&mut self) {
        let Some(m) = &self.osd.menu else { return };
        let more = m.about().map(|tab| self.more(tab)).unwrap_or_default();
        self.osd.fill_menu(ui::first_menu(self.info_on, self.window().fullscreen().is_some()), more);
    }

    /// What there is to do about `tab`.
    fn more(&self, tab: u8) -> Vec<Item> {
        let rows = self.rows(tab);
        // The choices of a row under its title, which ends with its key.
        let choices = |id: Setting| {
            let row = rows.iter().find(|r| r.id == id);
            let Some((Row { title, .. }, Kind::Choices { names, selected })) = row.map(|r| (r, &r.kind)) else {
                return Vec::new();
            };
            let words = title.split("  ").next().unwrap_or(title);
            let mut v = vec![Item::new(Do::Title, words, "").apart()];
            v.extend(
                names
                    .iter()
                    .enumerate()
                    .map(|(i, n)| Item::new(Do::Choose(id, i as u8), n.as_str(), "").on(*selected == Some(i))),
            );
            v
        };
        // A row that is on or off is a single item.
        let switch = |id, name: &str, key, on: bool| Item::new(Do::Choose(id, !on as u8), name, key).on(on);
        let s = &self.settings;
        let mut v = Vec::new();
        match tab {
            tab::PLAYBACK => {
                v = choices(Setting::Speed);
                v[0].key = "[ ]";
                let mut end = choices(Setting::Repeat);
                end[0].key = "R";
                v.append(&mut end);
                v.push(switch(Setting::Shuffle, t().shuffle, "X", s.shuffle).apart());
            }
            tab::PICTURE => {
                v = ui::turn_items();
                let mut shapes = choices(Setting::Aspect);
                shapes[0].key = "Z";
                v.append(&mut shapes);
                v.push(Item::new(Do::Zoom(1), t().zoom_in, "Ctrl +").icon(Icon::ZoomIn).apart());
                v.push(Item::new(Do::Zoom(-1), t().zoom_out, "Ctrl \u{2212}").icon(Icon::ZoomOut));
                v.push(Item::new(Do::Reset, t().picture_reset, "").icon(Icon::Picture));
            }
            tab::SOUND => {
                v.push(Item::new(Do::Mute, t().menu_mute, "M").icon(Icon::Muted).on(self.clock.muted()));
                let mut tracks = choices(Setting::AudioTrack);
                match tracks.first_mut() {
                    Some(title) => title.key = "A",
                    None => tracks.push(Item::new(Do::Title, t().no_audio, "").apart()),
                }
                // There is room for the whole name here.
                let all = self.pipeline.as_ref().map_or(&[][..], |p| &p.info.audio_tracks);
                for (item, (i, track)) in tracks.iter_mut().skip(1).zip(all.iter().enumerate()) {
                    item.name = tracks::name(track, i);
                }
                v.append(&mut tracks);
            }
            _ => {
                v = choices(Setting::SubTrack);
                v[0].key = "V";
                for (item, name) in v.iter_mut().skip(2).zip(self.subs.full_names()) {
                    item.name = name.into();
                }
                v.append(&mut choices(Setting::SubSize));
                v.push(switch(Setting::SubBox, t().background_black, "", s.sub_box));
                let delay = fill(t().subtitle_delay, &[&format!("{:+.1}", self.subs.delay as f64 / 1e6)]);
                v.push(Item::new(Do::Title, delay, "").apart());
                v.push(Item::new(Do::Delay(-100), t().subtitles_earlier, "G"));
                v.push(Item::new(Do::Delay(100), t().subtitles_later, "H"));
            }
        }
        v
    }

    /// A key while the menu is open; `false` if it is not for the menu.
    pub(super) fn on_menu_key(&mut self, event_loop: &ActiveEventLoop, key: &Key) -> bool {
        match key {
            Key::Named(NamedKey::ArrowDown) => self.osd.step_menu(true),
            Key::Named(NamedKey::ArrowUp) => self.osd.step_menu(false),
            Key::Named(NamedKey::ArrowRight) => {
                if let Some(Do::More(tab)) = self.osd.menu_choice() {
                    self.go_into(tab);
                }
            }
            Key::Named(NamedKey::ArrowLeft) => {
                self.osd.close_more();
            }
            Key::Named(NamedKey::Enter | NamedKey::Space) => match self.osd.menu_choice() {
                Some(Do::More(tab)) => self.go_into(tab),
                Some(d) => self.do_menu(event_loop, d),
                None => {}
            },
            Key::Named(NamedKey::Escape) => {
                if !self.osd.close_more() {
                    self.osd.close_panels();
                }
            }
            // On its own it is no key yet.
            Key::Named(NamedKey::Shift | NamedKey::Control | NamedKey::Alt | NamedKey::Super) => {}
            // Any other key does what it always does.
            _ => {
                self.osd.close_panels();
                return false;
            }
        }
        true
    }

    /// Opens the second menu with its first item chosen.
    fn go_into(&mut self, tab: u8) {
        self.osd.open_more(tab);
        self.fill_menu();
        self.osd.enter_more();
    }

    pub(super) fn do_menu(&mut self, event_loop: &ActiveEventLoop, d: Do) {
        match d {
            Do::More(tab) => {
                self.osd.open_more(tab);
                return self.fill_menu();
            }
            Do::Back => {
                self.osd.close_more();
                return;
            }
            Do::Title => return,
            _ if d.stays() => {}
            _ => {
                self.osd.close_panels();
            }
        }
        match d {
            Do::Open => self.pick_files(false),
            Do::NewWindow => spawn_window(None),
            Do::Choose(what, i) => self.choose(what, i),
            Do::Turn(by) => self.turn_by(by),
            Do::Zoom(by) => self.set_zoom(self.view.zoom * 1.1f32.powi(by as i32)),
            Do::Reset => self.reset_picture(),
            Do::Mute => self.toggle_mute(),
            Do::Delay(ms) => self.delay_subtitles(ms),
            Do::List => self.osd.toggle_list(self.playlist.at(), self.playlist.len()),
            Do::Range => self.mark_loop(),
            Do::Shot => self.screenshot(),
            Do::Fullscreen => self.toggle_fullscreen(),
            Do::Info => self.info_on = !self.info_on,
            Do::Keys => self.osd.toggle_help(),
            Do::Settings => self.osd.toggle_settings(),
            Do::Quit => event_loop.exit(),
            Do::More(_) | Do::Back | Do::Title => {}
        }
        self.fill_menu();
    }
}
