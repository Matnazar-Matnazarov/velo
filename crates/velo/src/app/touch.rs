//! Fingers on a touch screen. They have no place they rest at and no second
//! button, so they get gestures of their own: a tap shows the controls, two
//! taps jump, a drag across seeks, up and down it changes the volume, two
//! fingers zoom, and holding still opens the menu.
//!
//! `Fingers` turns what the system reports into gestures and knows nothing of
//! the player; what comes of them is at the end.

use winit::event::{Touch, TouchPhase};

use super::*;

type Point = (f32, f32);

/// Movement up to this is that of a finger that means to stay.
const SLOP: f32 = 12.0;
const HOLD: Duration = Duration::from_millis(500);
/// Two taps are one gesture if they come this soon and this close.
const AGAIN: (Duration, f32) = (Duration::from_millis(300), 48.0);

/// What a finger came down on.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ground {
    /// Buttons, sliders and the start screen: a finger is a pointer there.
    Control,
    List,
    Picture,
    /// A picture larger than the window, which can be moved around in it.
    Zoomed,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Gesture {
    Press(Point),
    Move(Point),
    Release,
    Tap(Point),
    DoubleTap(Point),
    Hold(Point),
    /// Sideways from where it began, in all, and whether that was the end.
    Seek(f32, bool),
    /// Up since the last one.
    Volume(f32),
    Pan(Point),
    /// How much further apart two fingers are, and how far both have moved.
    Zoom(f32, Point),
    /// Down since the last one.
    Scroll(f32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Doing {
    Nothing,
    Pointing,
    /// It may still become anything.
    Waiting(Instant),
    Seeking,
    Volume,
    Panning,
    Scrolling,
    Zooming,
    /// The rest of this touch means nothing any more.
    Over,
}

pub struct Fingers {
    down: Vec<(u64, Point)>,
    /// Where the first one came down, and on what.
    start: Point,
    ground: Ground,
    doing: Doing,
    tapped: Option<(Instant, Point)>,
}

fn apart(a: Point, b: Point) -> f32 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

impl Fingers {
    pub fn new() -> Self {
        Self { down: Vec::new(), start: (0.0, 0.0), ground: Ground::Picture, doing: Doing::Nothing, tapped: None }
    }

    /// When `held` has something to say if nothing moves until then.
    pub fn deadline(&self) -> Option<Instant> {
        match self.doing {
            Doing::Waiting(since) => Some(since + HOLD),
            _ => None,
        }
    }

    fn held(&mut self, now: Instant) -> Option<Gesture> {
        self.deadline().filter(|at| now >= *at)?;
        self.doing = Doing::Over;
        self.tapped = None;
        Some(Gesture::Hold(self.start))
    }

    fn came(&mut self, id: u64, at: Point, ground: Ground, now: Instant) -> Option<Gesture> {
        // The end of one with this number was missed.
        self.down.retain(|f| f.0 != id);
        self.down.push((id, at));
        match self.down.len() {
            1 => {
                (self.start, self.ground) = (at, ground);
                self.doing = Doing::Waiting(now);
                if ground == Ground::Control {
                    self.doing = Doing::Pointing;
                    return Some(Gesture::Press(at));
                }
                None
            }
            2 if matches!(self.doing, Doing::Waiting(_) | Doing::Panning) && self.ground != Ground::List => {
                self.doing = Doing::Zooming;
                None
            }
            _ => None,
        }
    }

    fn moved(&mut self, id: u64, at: Point) -> Option<Gesture> {
        let i = self.down.iter().position(|f| f.0 == id)?;
        let from = std::mem::replace(&mut self.down[i].1, at);
        let step = (at.0 - from.0, at.1 - from.1);
        if self.doing == Doing::Zooming {
            let other = self.down.get(1 - i.min(1)).filter(|_| i < 2)?.1;
            // Fingers next to each other would make every tremble a leap.
            let factor = apart(at, other).max(24.0) / apart(from, other).max(24.0);
            return Some(Gesture::Zoom(factor, (step.0 / 2.0, step.1 / 2.0)));
        }
        if i > 0 {
            return None;
        }
        let all = (at.0 - self.start.0, at.1 - self.start.1);
        if matches!(self.doing, Doing::Waiting(_)) {
            if all.0.hypot(all.1) < SLOP {
                return None;
            }
            self.doing = match self.ground {
                Ground::List => Doing::Scrolling,
                Ground::Zoomed => Doing::Panning,
                _ if all.0.abs() > all.1.abs() => Doing::Seeking,
                _ => Doing::Volume,
            };
            self.tapped = None;
            // What it took to be sure does not count, or everything would jump.
            self.start = at;
            return None;
        }
        match self.doing {
            Doing::Pointing => Some(Gesture::Move(at)),
            Doing::Seeking => Some(Gesture::Seek(all.0, false)),
            Doing::Volume => Some(Gesture::Volume(-step.1)),
            Doing::Panning => Some(Gesture::Pan(step)),
            Doing::Scrolling => Some(Gesture::Scroll(step.1)),
            _ => None,
        }
    }

    /// `lifted` is false when the system has taken the touch for itself.
    fn left(&mut self, id: u64, lifted: bool, now: Instant) -> Option<Gesture> {
        let i = self.down.iter().position(|f| f.0 == id)?;
        let (_, at) = self.down.remove(i);
        let done = std::mem::replace(&mut self.doing, if self.down.is_empty() { Doing::Nothing } else { Doing::Over });
        match done {
            Doing::Pointing => Some(Gesture::Release),
            Doing::Seeking => Some(Gesture::Seek(at.0 - self.start.0, true)),
            Doing::Waiting(_) if lifted => {
                let before = self.tapped.take().filter(|t| now - t.0 <= AGAIN.0 && apart(t.1, at) <= AGAIN.1);
                if before.is_some() && self.ground != Ground::List {
                    return Some(Gesture::DoubleTap(at));
                }
                self.tapped = Some((now, at));
                Some(Gesture::Tap(at))
            }
            _ => None,
        }
    }
}

impl Player {
    pub(super) fn on_touch(&mut self, event_loop: &ActiveEventLoop, t: Touch) {
        let at = t.location.to_logical::<f32>(self.window().scale_factor()).into();
        let now = Instant::now();
        let gesture = match t.phase {
            TouchPhase::Started => self.fingers.came(t.id, at, self.ground(at), now),
            TouchPhase::Moved => self.fingers.moved(t.id, at),
            TouchPhase::Ended => self.fingers.left(t.id, true, now),
            TouchPhase::Cancelled => self.fingers.left(t.id, false, now),
        };
        if let Some(g) = gesture {
            self.do_gesture(event_loop, g);
        }
    }

    /// A finger may have been held still long enough by now.
    pub(super) fn mind_fingers(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(g) = self.fingers.held(Instant::now()) {
            self.do_gesture(event_loop, g);
            self.window().request_redraw();
        }
    }

    fn ground(&self, (x, y): Point) -> Ground {
        if self.welcome.is_some() {
            return Ground::Control;
        }
        match self.osd.hit(x, y) {
            Hit::Item(_) => Ground::List,
            // With a panel open the first tap closes it.
            Hit::Video | Hit::None if self.view.zoom > 1.0 => Ground::Zoomed,
            Hit::Video | Hit::None => Ground::Picture,
            _ => Ground::Control,
        }
    }

    fn do_gesture(&mut self, event_loop: &ActiveEventLoop, g: Gesture) {
        let (w, h) = self.logical_size();
        match g {
            Gesture::Press((x, y)) => {
                self.on_pointer_move(x, y);
                self.press_at(event_loop, (x, y));
            }
            Gesture::Move((x, y)) => self.on_pointer_move(x, y),
            Gesture::Release => {
                self.on_release();
                self.lift();
            }
            Gesture::Tap((x, y)) => match self.osd.hit(x, y) {
                Hit::Item(_) => {
                    self.press_at(event_loop, (x, y));
                    self.lift();
                }
                _ if self.osd.close_panels() => {}
                _ => self.osd.toggle(),
            },
            // As on every phone: back on the left, on to the right.
            Gesture::DoubleTap((x, _)) => {
                if x < w / 3.0 {
                    self.seek_by(-self.seek_short());
                } else if x > w * 2.0 / 3.0 {
                    self.seek_by(self.seek_short());
                } else {
                    self.toggle_pause();
                }
            }
            Gesture::Hold(at) => {
                self.open_menu(at);
                self.lift();
            }
            Gesture::Seek(by, done) => self.swipe(by / w.max(1.0), done),
            Gesture::Volume(up) => self.volume_by(up / h.max(1.0)),
            Gesture::Pan(by) => self.pan(by),
            Gesture::Zoom(factor, by) => {
                self.set_zoom(self.view.zoom * factor);
                self.pan(by);
            }
            Gesture::Scroll(by) => self.osd.drag_list(by),
        }
    }

    /// No finger, no place to highlight.
    fn lift(&mut self) {
        self.osd.pointer = None;
        self.osd.hover = Hit::None;
    }

    pub(super) fn pan(&mut self, (dx, dy): Point) {
        let (w, h) = self.logical_size();
        if let Some(r) = &self.renderer {
            r.pan(&mut self.view, (2.0 * dx / w, -2.0 * dy / h));
        }
    }

    /// Seeks by a drag over `part` of the width of the window. All of it is a
    /// tenth of the video, so that both a clip and a film can be aimed at.
    fn swipe(&mut self, part: f32, done: bool) {
        let Some(d) = self.duration() else { return };
        let from = *self.swiped_from.get_or_insert(self.shown_pts);
        let width = (d / 10).clamp(60_000_000, 600_000_000).min(d);
        let to = (from + (width as f64 * part as f64) as Micros).clamp(0, d);
        let moved = (to - from) / 1_000_000;
        let sign = if moved < 0 { "\u{2212}" } else { "+" };
        let (at, by) = (ui::format_time(to), moved.abs());
        self.osd.flash(Flash::Text(format!("{at}   {sign}{by} s")));
        self.osd.poke();
        self.scrub_to(to, done);
        if done {
            self.swiped_from = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: Ground = Ground::Picture;

    fn after(ms: u64) -> impl Fn(Instant) -> Instant {
        move |t| t + Duration::from_millis(ms)
    }

    #[test]
    fn taps() {
        let (mut f, t) = (Fingers::new(), Instant::now());
        assert_eq!(f.came(1, (50.0, 50.0), P, t), None);
        // A finger never stays quite still.
        assert_eq!(f.moved(1, (54.0, 47.0)), None);
        assert_eq!(f.left(1, true, after(80)(t)), Some(Gesture::Tap((54.0, 47.0))));
        assert_eq!(f.came(2, (60.0, 50.0), P, after(200)(t)), None);
        assert_eq!(f.left(2, true, after(260)(t)), Some(Gesture::DoubleTap((60.0, 50.0))));
        // The third does not make another pair with the second.
        f.came(3, (60.0, 50.0), P, after(300)(t));
        assert_eq!(f.left(3, true, after(350)(t)), Some(Gesture::Tap((60.0, 50.0))));
        // Too far away, and too late.
        f.came(4, (300.0, 50.0), P, after(400)(t));
        assert_eq!(f.left(4, true, after(450)(t)), Some(Gesture::Tap((300.0, 50.0))));
        f.came(5, (300.0, 50.0), P, after(900)(t));
        assert_eq!(f.left(5, true, after(950)(t)), Some(Gesture::Tap((300.0, 50.0))));
        assert_eq!(f.deadline(), None);
    }

    #[test]
    fn holding_still_is_not_a_tap_as_well() {
        let (mut f, t) = (Fingers::new(), Instant::now());
        f.came(1, (5.0, 5.0), P, t);
        assert_eq!(f.deadline(), Some(t + HOLD));
        assert_eq!(f.held(after(400)(t)), None);
        assert_eq!(f.held(after(500)(t)), Some(Gesture::Hold((5.0, 5.0))));
        assert_eq!((f.held(after(600)(t)), f.moved(1, (90.0, 5.0))), (None, None));
        assert_eq!(f.left(1, true, after(700)(t)), None);
    }

    #[test]
    fn drags_go_one_way_and_stay_that_way() {
        let (mut f, t) = (Fingers::new(), Instant::now());
        f.came(1, (100.0, 100.0), P, t);
        assert_eq!(f.moved(1, (120.0, 105.0)), None);
        assert_eq!(f.moved(1, (150.0, 300.0)), Some(Gesture::Seek(30.0, false)));
        assert_eq!(f.left(1, true, t), Some(Gesture::Seek(30.0, true)));
        f.came(1, (100.0, 100.0), P, t);
        f.moved(1, (100.0, 80.0));
        assert_eq!(f.moved(1, (180.0, 70.0)), Some(Gesture::Volume(10.0)));
        assert_eq!(f.left(1, true, t), None);
        f.came(1, (100.0, 100.0), Ground::List, t);
        f.moved(1, (120.0, 100.0));
        assert_eq!(f.moved(1, (120.0, 90.0)), Some(Gesture::Scroll(-10.0)));
    }

    #[test]
    fn two_fingers_zoom_and_leave_nothing_behind() {
        let (mut f, t) = (Fingers::new(), Instant::now());
        f.came(1, (100.0, 100.0), P, t);
        assert_eq!(f.came(2, (200.0, 100.0), P, t), None);
        assert_eq!(f.moved(2, (300.0, 100.0)), Some(Gesture::Zoom(2.0, (50.0, 0.0))));
        assert_eq!(f.moved(1, (200.0, 100.0)), Some(Gesture::Zoom(0.5, (50.0, 0.0))));
        // A third one does nothing.
        assert_eq!((f.came(3, (0.0, 0.0), P, t), f.moved(3, (50.0, 50.0))), (None, None));
        // The last finger to go is not a tap or a drag.
        assert_eq!((f.left(1, true, t), f.moved(2, (0.0, 0.0))), (None, None));
        assert_eq!((f.left(3, true, t), f.left(2, true, t)), (None, None));
        assert_eq!(f.doing, Doing::Nothing);
    }

    #[test]
    fn a_finger_on_a_control_is_a_pointer() {
        let (mut f, t) = (Fingers::new(), Instant::now());
        assert_eq!(f.came(7, (10.0, 10.0), Ground::Control, t), Some(Gesture::Press((10.0, 10.0))));
        assert_eq!(f.moved(7, (12.0, 10.0)), Some(Gesture::Move((12.0, 10.0))));
        assert_eq!(f.came(8, (90.0, 90.0), P, t), None);
        assert_eq!(f.left(7, false, t), Some(Gesture::Release));
        assert_eq!(f.left(8, true, t), None);
        // One nobody has heard of.
        assert_eq!((f.moved(9, (1.0, 1.0)), f.left(9, true, t)), (None, None));
    }
}
