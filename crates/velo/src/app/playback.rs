use super::*;

impl Player {
    pub(super) fn seek_to(&mut self, to: Micros) {
        if self.is_live() {
            self.osd.flash(Flash::Text(t().no_seeking.into()));
            return;
        }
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
        self.land_at(to);
        if let Some(m) = &mut self.media {
            m.seeked(to);
        }
    }

    /// Shows the picture at `to` next, which the decoder is on its way to.
    pub(super) fn land_at(&mut self, to: Micros) {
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
        (self.stepped, self.lost) = (false, false);
        self.ended = false;
        self.range_done = false;
        self.clock.reset_to(to);
    }

    /// The next picture of the current seek, if the decoder has one ready.
    /// Whatever else it reports is dealt with here, so nothing is missed.
    pub(super) fn poll_frame(&mut self) -> Option<VideoFrame> {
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
                Output::Lost { generation, .. } if generation != self.generation => {}
                Output::Lost { why: e, .. } => {
                    log::error!("{e}");
                    if !self.started {
                        self.broken = Some(fill(t().no_connection, &[&e]));
                        return None;
                    }
                    // Playing on seeks to the same place, which asks again.
                    self.clock.hold(false);
                    self.clock.pause();
                    (self.stalled, self.stepped, self.lost) = (None, true, true);
                    self.osd.flash(Flash::Text(t().connection_lost.into()));
                    self.osd.poke();
                    self.window().request_redraw();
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
    pub(super) fn pump(&mut self) -> Option<Instant> {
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
                            r.show(frame);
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
                // The network was waited for already: gather enough first.
                self.clock.hold(self.stalled.is_some());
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
                r.show(frame);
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
        let network = self.mind_network();
        if self.clock.paused() || self.ended {
            return network;
        }
        let Some(pts) = self.next.as_ref().map(|f| f.pts) else { return network };
        if self.stalled.is_some() { network } else { Some(self.clock.instant_of(pts)) }
    }

    /// A stream without an end: there is only what is sent now.
    pub(super) fn is_live(&self) -> bool {
        self.pipeline.as_ref().and_then(|p| p.net.as_ref()).is_some_and(|n| n.is_live())
    }

    /// Stands still while the network does not keep up, until there is enough
    /// to go on for a while. Returns when to look again.
    fn mind_network(&mut self) -> Option<Instant> {
        /// So far behind the clock is a picture that is missing.
        const BEHIND: Micros = 60_000;
        let net = self.pipeline.as_ref()?.net.as_ref()?;
        let seeking = self.seek_target.is_some() || !self.started;
        let idle = self.clock.paused() && !seeking && self.stalled.is_none();
        if idle || self.ended || self.finish_at.is_some() {
            return None;
        }
        let s = net.state();
        if self.stalled.is_none() {
            // It is the network, and not a slow decoder.
            let short = !s.full && s.ahead < 0.25;
            let behind = self.clock.now() > self.shown_pts + self.frame_time + BEHIND;
            let missing = self.next.is_none() && (seeking || behind);
            if short && missing {
                // At the start and after a seek there is nothing ready yet.
                self.stalls += !seeking as u64;
                log::debug!("waiting for the network, {:.1} s ahead", s.ahead);
                self.stalled = Some(Instant::now());
                self.clock.hold(true);
                if !seeking {
                    // Nothing is late when it goes on.
                    self.clock.set(self.shown_pts + self.frame_time);
                }
            }
        } else {
            // The more often it happens, the more is kept ready.
            let enough = 1.0 + self.stalls.min(9) as f64;
            if self.next.is_some() && (s.full || s.ahead >= enough || self.clock.paused()) {
                self.stalled = None;
                self.clock.hold(false);
            }
        }
        Some(Instant::now() + Duration::from_millis(50))
    }

    pub(super) fn duration(&self) -> Option<Micros> {
        self.pipeline.as_ref().and_then(|p| p.info.duration)
    }

    pub(super) fn toggle_pause(&mut self) {
        if self.ended || self.range_done {
            self.seek_to(self.range_start());
            self.clock.resume();
        } else if self.lost && self.is_live() {
            // What is sent now is all there is to go on with.
            return self.ask_for(self.path.clone());
        } else {
            if self.stepped {
                self.seek_to(self.seek_target.unwrap_or(self.shown_pts));
            }
            self.clock.toggle();
        }
        self.osd.flash(if self.clock.paused() { Flash::Pause } else { Flash::Play });
    }

    /// Where playing again starts: A while an A-B range is set.
    pub(super) fn range_start(&self) -> Micros {
        match self.loop_ab {
            Some((a, Some(_))) => a,
            _ => 0,
        }
    }

    /// Sets the start of the A-B range, then its end, then clears both.
    pub(super) fn mark_loop(&mut self) {
        let now = self.shown_pts;
        let time = ui::format_time;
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
    pub(super) fn drag_mark(&mut self, x: f32, force: bool) {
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
    pub(super) fn step_frame(&mut self, dir: i32) {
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

    pub(super) fn step_chapter(&mut self, dir: i32) {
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
            (c, _) => fill(t().chapter, &[&ui::format_time(c.map_or(0, |c| c.start))]),
        };
        let to = to.map(|c| c.start).or((dir < 0 && !chapters.is_empty()).then_some(0));
        self.osd.flash(Flash::Text(text));
        self.osd.poke();
        if let Some(to) = to {
            self.seek_to(to);
        }
    }

    pub(super) fn keyframes(&self) -> &[Micros] {
        self.pipeline.as_ref().map_or(&[], |p| &p.info.keyframes)
    }

    pub(super) fn keyframe_before(&self, t: Micros) -> Option<Micros> {
        let k = self.keyframes();
        let i = k.partition_point(|&x| x <= t);
        (i > 0).then(|| k[i - 1])
    }

    pub(super) fn keyframe_after(&self, t: Micros) -> Option<Micros> {
        let k = self.keyframes();
        k.get(k.partition_point(|&x| x < t)).copied()
    }

    /// Expected milliseconds for an exact seek to `t`.
    pub(super) fn seek_cost_ms(&self, t: Micros) -> f64 {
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
    pub(super) fn landing(&self, base: Micros, target: Micros) -> Micros {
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

    pub(super) fn seek_by(&mut self, d: Micros) {
        let base = if self.seek_target.is_some() { self.seek_target.unwrap_or(self.shown_pts) } else { self.clock.now() };
        let to = self.landing(base, base + d);
        self.seek_to(to);
        let moved = (to - base) as f64 / 1e6;
        let text = if moved >= 0.0 { format!("+{:.0} s", moved) } else { format!("\u{2212}{:.0} s", -moved) };
        self.osd.flash(Flash::Text(text));
        self.osd.poke();
    }

    pub(super) fn set_speed(&mut self, speed: f64) {
        let pos = self.shown_pts;
        self.clock.set_speed(speed);
        // Buffered sound was stretched for the old speed: refill from here.
        if self.pipeline.is_some() {
            self.seek_to(pos);
        }
        self.osd.flash(Flash::Text(fill(t().speed, &[&ui::format_speed(speed)])));
        self.osd.poke();
    }

    pub(super) fn step_speed(&mut self, dir: i32) {
        let cur = self.clock.speed();
        let next = if dir > 0 {
            SPEEDS.iter().copied().find(|&s| s > cur + 1e-3).unwrap_or(cur)
        } else {
            SPEEDS.iter().rev().copied().find(|&s| s < cur - 1e-3).unwrap_or(cur)
        };
        if (next - cur).abs() > 1e-3 {
            self.set_speed(next);
        } else {
            self.osd.flash(Flash::Text(fill(t().speed, &[&ui::format_speed(cur)])));
        }
    }

    pub(super) fn seek_short(&self) -> Micros {
        self.settings.seek_short as Micros * 1_000_000
    }

    pub(super) fn seek_long(&self) -> Micros {
        self.settings.seek_long as Micros * 1_000_000
    }

    pub(super) fn scrub(&mut self, x: f32, force: bool) {
        let Some(d) = self.duration() else { return };
        self.scrub_to((d as f64 * self.osd.seek_fraction(x) as f64) as Micros, force);
    }

    /// Seeks while something is being dragged: not more often than there is
    /// time to show a picture, unless `force`d to.
    pub(super) fn scrub_to(&mut self, t: Micros, force: bool) {
        let now = Instant::now();
        if !force && now - self.last_scrub < SCRUB_EVERY {
            return;
        }
        self.last_scrub = now;
        self.seek_to(t);
        self.shown_pts = t;
    }
}
