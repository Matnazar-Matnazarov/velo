use super::files::open_sound;
use super::*;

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

/// Ends and step of a slider: percent, or seconds for the subtitle delay.
fn slider_range(id: Setting) -> (f32, f32, f32) {
    match id {
        Setting::Brightness => (-50.0, 50.0, 1.0),
        Setting::Contrast => (50.0, 150.0, 1.0),
        Setting::SubDelay => (-5.0, 5.0, 0.1),
        _ => (0.0, 200.0, 1.0),
    }
}

/// Where a slider changes nothing.
fn neutral(id: Setting) -> f32 {
    if matches!(id, Setting::Contrast | Setting::Saturation) { 100.0 } else { 0.0 }
}

/// Value of a slider at `k` (0..1), on whole steps. Near the neutral place
/// it snaps to it, so that is easy to find again.
fn slider_at(id: Setting, k: f32) -> f32 {
    let (from, to, step) = slider_range(id);
    let v = from + (to - from) * k;
    if (v - neutral(id)).abs() < (to - from) * 0.02 { neutral(id) } else { (v / step).round() * step }
}

impl Player {
    pub(super) fn set_audio_track(&mut self, stream: usize) {
        let Some(p) = &mut self.pipeline else { return };
        // From stereo to surround sound or back: other speakers are needed.
        let track = p.info.audio_tracks.iter().find(|a| a.index == stream);
        if let Some((rate, channels)) = track.map(|a| (a.sample_rate, a.channels))
            && !self.clock.is_heard_as(channels)
            && let Ok(o) = open_sound(rate, channels, self.proxy.clone())
        {
            p.set_sink(Some(o.sink()));
            self.clock.attach_audio(o);
        }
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

    pub(super) fn cycle_audio(&mut self) {
        let Some(p) = &self.pipeline else { return };
        let all = &p.info.audio_tracks;
        if all.len() < 2 {
            self.osd.flash(Flash::Text(if all.is_empty() { t().no_audio } else { t().one_audio }.into()));
            return;
        }
        let i = all.iter().position(|s| Some(s.index) == self.audio_track).map_or(0, |i| (i + 1) % all.len());
        self.set_audio_track(all[i].index);
    }

    pub(super) fn set_zoom(&mut self, z: f32) {
        self.view.zoom = z.clamp(*ZOOM.start(), *ZOOM.end());
        // Snap to the natural size when passing close to it.
        if (self.view.zoom - 1.0).abs() < 0.02 {
            self.view.zoom = 1.0;
            self.view.pan = (0.0, 0.0);
        }
        self.osd.flash(Flash::Text(fill(t().zoom, &[&percent(self.view.zoom)])));
    }

    pub(super) fn cycle_aspect(&mut self) {
        let i = ASPECTS.iter().position(|&a| a == self.view.aspect).map_or(0, |i| (i + 1) % ASPECTS.len());
        self.view.aspect = ASPECTS[i];
        self.osd.flash(Flash::Text(fill(t().aspect, &[&aspect_names()[i]])));
    }

    /// Lays the picture down as `turn` says, on top of what the file asks for.
    pub(super) fn set_turn(&mut self, turn: Turn) {
        self.turn = turn;
        self.view.turn = self.file_turn.then(turn);
        self.view.pan = (0.0, 0.0);
    }

    /// Turns or mirrors the picture as it is seen now.
    pub(super) fn turn_by(&mut self, by: Turn) {
        self.set_turn(self.turn.then(by));
        let text = if self.turn.mirrored { t().turned_mirrored } else { t().turned };
        self.osd.flash(Flash::Text(fill(text, &[&(self.turn.quarters as u32 * 90)])));
    }

    /// Shows the picture as the file has it.
    pub(super) fn reset_picture(&mut self) {
        self.set_turn(Turn::default());
        self.view = velo_render::View {
            turn: self.view.turn,
            pixel_aspect: self.view.pixel_aspect,
            ..Default::default()
        };
        self.osd.flash(Flash::Text(t().picture_was_reset.into()));
    }

    pub(super) fn delay_subtitles(&mut self, ms: i64) {
        self.subs.delay = if ms == 0 { 0 } else { self.subs.delay + ms * 1000 };
        self.osd.flash(Flash::Text(fill(t().subtitle_delay, &[&seconds(self.subs.delay)])));
    }

    /// Rows of a settings tab.
    pub(super) fn rows(&self, tab: u8) -> Vec<Row> {
        let secs = |s: &u32| if *s >= 60 && s.is_multiple_of(60) { format!("{}m", s / 60) } else { format!("{s}s") };
        let row = |id, title: &str, names: Vec<String>, selected| Row {
            id,
            title: title.into(),
            kind: Kind::Choices { names, selected },
        };
        let strings = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let slider = |id: Setting, title: &str| {
            let (from, to, _) = slider_range(id);
            let v = self.slider_value(id);
            let place = |v: f32| ((v - from) / (to - from)).clamp(0.0, 1.0);
            let value = match id {
                Setting::SubDelay => format!("{v:+.1}"),
                Setting::Brightness => format!("{v:+.0}"),
                _ => format!("{v:.0}"),
            };
            Row { id, title: title.into(), kind: Kind::Slider { at: place(v), neutral: place(neutral(id)), value } }
        };
        let s = &self.settings;
        match tab {
            tab::PLAYBACK => vec![
                row(
                    Setting::Speed,
                    t().speed_row,
                    SPEED_CHOICES.iter().map(|&v| ui::format_speed(v)).collect(),
                    SPEED_CHOICES.iter().position(|v| (v - self.clock.speed()).abs() < 1e-3),
                ),
                row(
                    Setting::Repeat,
                    t().when_over,
                    Repeat::ALL.iter().map(|r| r.label().into()).collect(),
                    Repeat::ALL.iter().position(|&r| r == s.repeat),
                ),
                row(Setting::Shuffle, t().order_row, strings(&[t().in_order, t().shuffle]), Some(s.shuffle as usize)),
            ],
            tab::PICTURE => vec![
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
                    Some(self.turn.quarters as usize),
                ),
                row(Setting::Mirror, t().mirror_row, strings(&[t().off, t().on]), Some(self.turn.mirrored as usize)),
                slider(Setting::Brightness, t().brightness),
                slider(Setting::Contrast, t().contrast),
                slider(Setting::Saturation, t().saturation),
            ],
            tab::SOUND => {
                let all = self.pipeline.as_ref().map_or(&[][..], |p| &p.info.audio_tracks);
                let mut v = Vec::new();
                if !all.is_empty() {
                    v.push(row(
                        Setting::AudioTrack,
                        t().audio_track,
                        all.iter().enumerate().map(|(i, t)| tracks::short_name(t, i)).collect(),
                        all.iter().position(|t| Some(t.index) == self.audio_track),
                    ));
                }
                v.push(row(
                    Setting::VolumeStep,
                    t().volume_step,
                    VOLUME_STEPS.iter().map(|v| format!("{v}%")).collect(),
                    VOLUME_STEPS.iter().position(|&v| v == s.volume_step),
                ));
                v
            }
            tab::SUBTITLES => {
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
                    row(
                        Setting::SubBox,
                        t().background,
                        strings(&[t().background_none, t().background_black]),
                        Some(s.sub_box as usize),
                    ),
                    slider(Setting::SubDelay, t().delay_row),
                ]
            }
            _ => vec![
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
        }
    }

    pub(super) fn choose(&mut self, row: Setting, i: u8) {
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
            Setting::Shuffle => return self.set_shuffle(i == 1),
            Setting::Speed => return self.set_speed(pick(&SPEED_CHOICES, i)),
            Setting::Aspect => return self.view.aspect = pick(&ASPECTS, i),
            Setting::Rotation => return self.set_turn(Turn { quarters: i % 4, ..self.turn }),
            Setting::Mirror => return self.set_turn(Turn { mirrored: i == 1, ..self.turn }),
            Setting::SubTrack => return self.subs.select((i as usize).checked_sub(1)),
            Setting::AudioTrack => {
                let stream = self.pipeline.as_ref().and_then(|p| p.info.audio_tracks.get(i as usize)).map(|s| s.index);
                if let Some(s) = stream.filter(|&s| Some(s) != self.audio_track) {
                    self.set_audio_track(s);
                }
                return;
            }
            // Sliders.
            Setting::Brightness | Setting::Contrast | Setting::Saturation | Setting::SubDelay => return,
        }
        self.settings.save();
    }

    /// What the slider of `id` stands at, in the units it shows.
    fn slider_value(&self, id: Setting) -> f32 {
        let tone = self.view.tone;
        match id {
            Setting::Brightness => tone.brightness * 100.0,
            Setting::Contrast => tone.contrast * 100.0,
            Setting::Saturation => tone.saturation * 100.0,
            Setting::SubDelay => self.subs.delay as f32 / 1e6,
            _ => 0.0,
        }
    }

    /// Moves the slider being dragged to the pointer.
    pub(super) fn slide(&mut self, x: f32) {
        let Some(id) = self.osd.sliding else { return };
        let Some(at) = self.osd.slider_fraction(id, x) else { return };
        let v = slider_at(id, at);
        let tone = &mut self.view.tone;
        match id {
            Setting::Brightness => tone.brightness = v / 100.0,
            Setting::Contrast => tone.contrast = v / 100.0,
            Setting::Saturation => tone.saturation = v / 100.0,
            Setting::SubDelay => self.subs.delay = (v * 1e6).round() as Micros,
            _ => {}
        }
    }

    /// Technical details for the overlay (key I).
    pub(super) fn info(&self) -> Vec<String> {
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
        let time = format!("{}.{:03}", ui::format_time(self.shown_pts), ms % 1000);
        lines.push(fill(t().info_time, &[&time, &ui::format_speed(self.clock.speed())]));
        if let Some(c) = ui::chapter_at(&p.info.chapters, self.shown_pts) {
            lines.push(fill(t().chapter, &[&c.title]));
        }
        lines
    }

    pub(super) fn volume_step(&self) -> f32 {
        self.settings.volume_step as f32 / 100.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sliders_reach_their_ends_and_snap_to_neutral() {
        for id in [Setting::Brightness, Setting::Contrast, Setting::Saturation, Setting::SubDelay] {
            let (from, to, _) = slider_range(id);
            assert_eq!((slider_at(id, 0.0), slider_at(id, 1.0)), (from, to), "{id:?}");
            let k = (neutral(id) - from) / (to - from);
            assert_eq!((slider_at(id, k), slider_at(id, k + 0.015)), (neutral(id), neutral(id)), "{id:?}");
            assert_ne!(slider_at(id, k + 0.04), neutral(id), "{id:?}");
        }
        assert!((slider_at(Setting::SubDelay, 0.6) - 1.0).abs() < 1e-4);
    }
}
