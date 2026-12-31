//! Playback clock.
//!
//! Runs on the monotonic system clock and is pulled onto the sound card's
//! clock while audio is playing, so video follows what is heard. When audio
//! stops advancing (it ended, or there is none) the system clock carries on
//! alone, so the picture never freezes waiting for sound.

use std::sync::Arc;
use std::time::{Duration, Instant};

use velo_audio::{AudioOutput, MAX_VOLUME};
use velo_core::{Micros, Playhead};

/// Audio and system clocks may differ this much before the clock is moved.
const MAX_DRIFT: Micros = 20_000;

pub struct Clock {
    /// Media position at `anchor`.
    base: Micros,
    anchor: Instant,
    paused: bool,
    /// It stands still only until more has come over the network.
    held: bool,
    audio: Option<AudioOutput>,
    last_audio: Option<Micros>,
    volume: f32,
    muted: bool,
    speed: f64,
    /// After a seek: stand still until the new sound is actually heard
    /// (devices such as Bluetooth play it 100-300 ms later). Without this
    /// the picture runs ahead and is then pulled back, repeating a moment.
    hold_since: Option<Instant>,
    /// Where the decode thread looks up what is due.
    playhead: Arc<Playhead>,
}

/// Longest wait for sound after a seek before the clock runs anyway.
const HOLD_MAX: Duration = Duration::from_millis(600);

impl Clock {
    pub fn new() -> Self {
        Self {
            base: 0,
            anchor: Instant::now(),
            paused: true,
            held: false,
            audio: None,
            last_audio: None,
            volume: 1.0,
            muted: false,
            speed: 1.0,
            hold_since: None,
            playhead: Arc::default(),
        }
    }

    /// Keeps `playhead` up to date from now on.
    pub fn report_to(&mut self, playhead: Arc<Playhead>) {
        self.playhead = playhead;
    }

    fn report(&self) {
        if self.paused || self.hold_since.is_some() {
            self.playhead.stand(self.base);
        } else {
            self.playhead.run(self.base, self.anchor, self.speed);
        }
    }

    pub fn attach_audio(&mut self, a: AudioOutput) {
        a.set_paused(self.paused);
        a.set_speed(self.speed);
        self.audio = Some(a);
        self.apply_volume();
    }

    /// Goes on without sound.
    pub fn detach_audio(&mut self) {
        let now = self.system_now();
        self.audio = None;
        self.last_audio = None;
        self.hold_since = None;
        self.set(now);
    }

    /// Whether the device needs no change for sound with this many channels.
    pub fn is_heard_as(&self, channels: u16) -> bool {
        self.audio.as_ref().is_none_or(|a| a.is_lost() || a.is_for(channels))
    }

    /// Whether there is a device that takes sound.
    pub fn is_heard(&self) -> bool {
        self.audio.as_ref().is_some_and(|a| !a.is_lost())
    }

    fn system_now(&self) -> Micros {
        if self.paused {
            self.base
        } else {
            self.base + (self.anchor.elapsed().as_micros() as f64 * self.speed) as Micros
        }
    }

    pub fn now(&mut self) -> Micros {
        if self.paused {
            return self.system_now();
        }
        if let Some(since) = self.hold_since {
            let heard = self.audio.as_ref().and_then(AudioOutput::position);
            match heard {
                Some(a) if a >= self.base => {
                    self.hold_since = None;
                    self.last_audio = Some(a);
                    self.set(a);
                    return a;
                }
                _ if self.audio.is_some() && since.elapsed() < HOLD_MAX => {
                    // Keep the anchor fresh so no time accrues while holding.
                    self.anchor = Instant::now();
                    return self.base;
                }
                _ => {
                    self.hold_since = None;
                    self.set(self.base);
                }
            }
        }
        let sys = self.system_now();
        if let Some(a) = self.audio.as_ref().and_then(AudioOutput::position)
            && self.last_audio != Some(a)
        {
            // Audio is advancing: it is the reference.
            self.last_audio = Some(a);
            if (a - sys).abs() > MAX_DRIFT {
                log::trace!("clock moved {} ms to audio", (a - sys) / 1000);
                self.set(a);
                return a;
            }
        }
        sys
    }

    pub fn set(&mut self, pos: Micros) {
        self.base = pos;
        self.anchor = Instant::now();
        self.report();
    }

    /// Jump after a seek: audio restarts from new samples, forget the old ones.
    pub fn reset_to(&mut self, pos: Micros) {
        self.set(pos);
        self.last_audio = None;
        if self.audio.is_some() {
            self.hold_since = Some(Instant::now());
        }
        // Nothing is late before the first picture from there is shown, which
        // sets the clock again.
        self.playhead.stand(pos);
    }

    /// Whether the viewer has stopped it.
    pub fn paused(&self) -> bool {
        self.paused && !self.held
    }

    /// Stands still without being paused, or goes on after that.
    pub fn hold(&mut self, on: bool) {
        if on && !self.paused {
            self.pause();
            self.held = true;
        } else if !on && self.held {
            self.held = false;
            self.resume();
        }
    }

    pub fn resume(&mut self) {
        if self.paused && !self.held {
            self.anchor = Instant::now();
            self.paused = false;
            if let Some(a) = &self.audio {
                a.set_paused(false);
                // Sound comes back after the device latency: wait for it here too.
                self.hold_since = Some(Instant::now());
            }
            self.report();
        }
    }

    pub fn pause(&mut self) {
        self.held = false;
        if !self.paused {
            self.base = self.system_now();
            self.paused = true;
            if let Some(a) = &self.audio {
                a.set_paused(true);
            }
            self.report();
        }
    }

    pub fn toggle(&mut self) {
        if self.paused() { self.resume() } else { self.pause() }
    }

    /// Media time at which the sound queued so far ends.
    pub fn sound_ends(&self) -> Option<Micros> {
        self.audio.as_ref().and_then(AudioOutput::queued_until)
    }

    /// Wall-clock instant at which the media reaches `pos` (if playing).
    pub fn instant_of(&mut self, pos: Micros) -> Instant {
        let ahead = ((pos - self.now()).max(0) as f64 / self.speed) as u64;
        Instant::now() + Duration::from_micros(ahead)
    }

    pub fn speed(&self) -> f64 {
        self.speed
    }

    /// Changes the speed; the caller seeks to `now()` so audio refills.
    pub fn set_speed(&mut self, speed: f64) {
        let now = self.system_now();
        self.speed = speed;
        self.set(now);
        if let Some(a) = &self.audio {
            a.set_speed(speed);
        }
    }

    pub fn change_volume(&mut self, delta: f32) -> f32 {
        self.volume = (self.volume + delta).clamp(0.0, MAX_VOLUME);
        self.muted = false;
        self.apply_volume();
        self.volume
    }

    pub fn set_volume(&mut self, v: f32) -> f32 {
        let d = v - self.volume;
        self.change_volume(d)
    }

    pub fn volume(&self) -> f32 {
        self.volume
    }

    pub fn muted(&self) -> bool {
        self.muted
    }

    pub fn toggle_mute(&mut self) -> bool {
        self.muted = !self.muted;
        self.apply_volume();
        self.muted
    }

    fn apply_volume(&self) {
        if let Some(a) = &self.audio {
            a.set_volume(if self.muted { 0.0 } else { self.volume });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_playhead_follows() {
        let mut c = Clock::new();
        let p = Arc::new(Playhead::default());
        c.report_to(p.clone());
        c.set(1_000_000);
        assert_eq!(p.now(), Some((1_000_000, false)));
        c.resume();
        assert!(p.now().unwrap().1);
        // During a seek nothing is late, until its picture is there.
        c.reset_to(8_000_000);
        assert_eq!(p.now(), Some((8_000_000, false)));
        c.set(8_000_000);
        assert!(p.now().unwrap().1);
        c.pause();
        assert!(!p.now().unwrap().1);
    }

    #[test]
    fn held_is_not_paused() {
        let mut c = Clock::new();
        c.hold(true);
        // It was the viewer who stopped it, or it has not begun.
        assert!(c.paused());
        c.hold(false);
        assert!(c.paused());
        c.resume();
        c.hold(true);
        let t = c.now();
        std::thread::sleep(Duration::from_millis(5));
        assert!(!c.paused() && c.now() == t);
        c.hold(false);
        std::thread::sleep(Duration::from_millis(5));
        assert!(c.now() > t);
        // Pausing while it is held stays when there is enough again.
        c.hold(true);
        c.toggle();
        c.hold(false);
        assert!(c.paused());
        c.toggle();
        assert!(!c.paused());
    }

    #[test]
    fn paused_clock_stands_still() {
        let mut c = Clock::new();
        c.set(5_000_000);
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(c.now(), 5_000_000);
        c.resume();
        std::thread::sleep(Duration::from_millis(5));
        assert!(c.now() >= 5_004_000);
        c.pause();
        let t = c.now();
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(c.now(), t);
    }
}
