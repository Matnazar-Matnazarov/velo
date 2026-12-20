//! Playback clock. Will be driven by the audio device once audio lands;
//! until then it follows the monotonic system clock.

use std::time::{Duration, Instant};

use kino_core::Micros;

pub struct Clock {
    /// Media position at `anchor`.
    base: Micros,
    anchor: Instant,
    paused: bool,
}

impl Clock {
    pub fn new() -> Self {
        Self { base: 0, anchor: Instant::now(), paused: true }
    }

    pub fn now(&self) -> Micros {
        if self.paused {
            self.base
        } else {
            self.base + self.anchor.elapsed().as_micros() as Micros
        }
    }

    pub fn set(&mut self, pos: Micros) {
        self.base = pos;
        self.anchor = Instant::now();
    }

    pub fn paused(&self) -> bool {
        self.paused
    }

    pub fn resume(&mut self) {
        if self.paused {
            self.anchor = Instant::now();
            self.paused = false;
        }
    }

    pub fn pause(&mut self) {
        if !self.paused {
            self.base = self.now();
            self.paused = true;
        }
    }

    pub fn toggle(&mut self) {
        if self.paused { self.resume() } else { self.pause() }
    }

    /// Wall-clock instant at which the media reaches `pos` (if playing).
    pub fn instant_of(&self, pos: Micros) -> Instant {
        let ahead = (pos - self.now()).max(0) as u64;
        Instant::now() + Duration::from_micros(ahead)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
