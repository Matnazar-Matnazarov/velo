//! Where playback is, for threads that do not keep the time themselves.

use std::sync::Mutex;
use std::time::Instant;

use crate::Micros;

#[derive(Clone, Copy)]
struct State {
    pos: Micros,
    /// Since when it runs from there, and how fast; `None` while it stands.
    running: Option<(Instant, f64)>,
}

/// The player's clock as last told: what is due now can be known from it at any
/// time without asking.
#[derive(Default)]
pub struct Playhead(Mutex<Option<State>>);

impl Playhead {
    fn state(&self) -> Option<State> {
        *self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set(&self, s: Option<State>) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = s;
    }

    /// Runs from `pos`, where it was at `at`.
    pub fn run(&self, pos: Micros, at: Instant, speed: f64) {
        self.set(Some(State { pos, running: Some((at, speed)) }));
    }

    pub fn stand(&self, pos: Micros) {
        self.set(Some(State { pos, running: None }));
    }

    /// Nothing is known until it is told again, as during a seek.
    pub fn forget(&self) {
        self.set(None);
    }

    /// Where it is, and whether it runs.
    pub fn now(&self) -> Option<(Micros, bool)> {
        let s = self.state()?;
        Some(match s.running {
            Some((at, speed)) => (s.pos + (at.elapsed().as_micros() as f64 * speed) as Micros, true),
            None => (s.pos, false),
        })
    }

    /// How far it is past `pts`; 0 while it stands or is unknown.
    pub fn past(&self, pts: Micros) -> Micros {
        match self.now() {
            Some((pos, true)) => (pos - pts).max(0),
            _ => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn runs_stands_and_forgets() {
        let p = Playhead::default();
        assert_eq!((p.now(), p.past(0)), (None, 0));
        p.run(1_000_000, Instant::now() - Duration::from_millis(500), 2.0);
        let (pos, running) = p.now().unwrap();
        assert!(running && (2_000_000..2_100_000).contains(&pos), "{pos}");
        assert!(p.past(1_500_000) >= 500_000 && p.past(9_000_000) == 0);
        p.stand(3_000_000);
        assert_eq!((p.now(), p.past(0)), (Some((3_000_000, false)), 0));
        p.forget();
        assert_eq!(p.now(), None);
    }
}
