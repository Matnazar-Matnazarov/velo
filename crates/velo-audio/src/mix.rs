//! From the channels of a file to the speakers there are. Every decoder says
//! where its channels stand; a channel without a speaker of its own is heard
//! from those next to it.

use crate::output::bend;

/// Where a channel stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Left,
    Right,
    /// Speech.
    Centre,
    /// Low effects, for a subwoofer.
    Low,
    SideLeft,
    SideRight,
    /// Behind, where there are speakers at the sides as well.
    BackLeft,
    BackRight,
    /// One speaker behind.
    Back,
}

use Place::*;

/// The speakers sound is made for: 2, 4, 6 (called 5.1) or 8 (7.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Speakers(usize);

/// Speakers and channels at most.
const MOST: usize = 8;

impl Speakers {
    pub const STEREO: Self = Self(2);

    /// Those of a device with `channels`, as far as they are of use.
    pub fn of(channels: usize) -> Self {
        Self(match channels {
            ..4 => 2,
            4 | 5 => 4,
            6 | 7 => 6,
            _ => 8,
        })
    }

    pub fn count(self) -> usize {
        self.0
    }

    /// In the order in which devices take them, on Linux and on Windows.
    pub(crate) fn places(self) -> &'static [Place] {
        match self.0 {
            2 => &[Left, Right],
            4 => &[Left, Right, SideLeft, SideRight],
            6 => &[Left, Right, Centre, Low, SideLeft, SideRight],
            _ => &[Left, Right, Centre, Low, BackLeft, BackRight, SideLeft, SideRight],
        }
    }
}

/// -3 dB: from two speakers as loud as from one.
const HALF: f32 = std::f32::consts::FRAC_1_SQRT_2;
/// Room for the centre and the sides beside the front.
const LEVEL: f32 = 1.0 / (1.0 + HALF);

/// The speakers a channel is heard from, and how loud.
fn heard(p: Place, has: impl Fn(Place) -> bool) -> [(Place, f32); 2] {
    let one = |p, v| [(p, v), (p, 0.0)];
    match p {
        _ if has(p) => one(p, 1.0),
        Centre => [(Left, HALF), (Right, HALF)],
        SideLeft => one(Left, HALF),
        SideRight => one(Right, HALF),
        BackLeft => one(if has(SideLeft) { SideLeft } else { Left }, HALF),
        BackRight => one(if has(SideRight) { SideRight } else { Right }, HALF),
        Back if has(SideLeft) => [(SideLeft, HALF), (SideRight, HALF)],
        Back => [(Left, 0.5), (Right, 0.5)],
        // An addition for a subwoofer: small speakers would only distort.
        Left | Right | Low => one(p, 0.0),
    }
}

/// Adds `frames` moments to `out`, one sample for each speaker of `to`;
/// `at(channel, frame)` gives a sample. Where several channels meet in one
/// speaker their peaks are bent, not cut off.
pub fn mix(out: &mut Vec<f32>, places: &[Place], to: Speakers, frames: usize, at: impl Fn(usize, usize) -> f32) {
    let speakers = to.places();
    let index = |p: Place| speakers.iter().position(|s| *s == p);
    // Two speakers behind are at the sides when there are no others.
    let behind = places.contains(&SideLeft);
    let level = if index(Centre).is_some() { 1.0 } else { LEVEL };
    let mut gains = [[0.0f32; MOST]; MOST];
    for (gains, p) in gains.iter_mut().zip(places) {
        let p = match p {
            BackLeft if !behind => SideLeft,
            BackRight if !behind => SideRight,
            p => *p,
        };
        for (speaker, v) in heard(p, |p| index(p).is_some()) {
            if let Some(i) = index(speaker) {
                gains[i] += v * level;
            }
        }
    }
    let met: [bool; MOST] = std::array::from_fn(|i| gains.iter().filter(|g| g[i] > 0.0).count() > 1);
    let channels = places.len().min(MOST);
    out.reserve(frames * speakers.len());
    for i in 0..frames {
        let mut sum = [0.0f32; MOST];
        for (c, gains) in gains[..channels].iter().enumerate() {
            let s = at(c, i);
            for (sum, gain) in sum.iter_mut().zip(gains) {
                *sum += s * gain;
            }
        }
        out.extend(sum.iter().zip(met).map(|(s, met)| if met { bend(*s) } else { *s }).take(speakers.len()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILM: [Place; 6] = [Centre, Left, Right, SideLeft, SideRight, Low];

    /// What the speakers give when only one channel has sound.
    fn alone(places: &[Place], speakers: usize, channel: usize) -> Vec<f32> {
        let mut out = Vec::new();
        mix(&mut out, places, Speakers::of(speakers), 1, |c, _| if c == channel { 0.5 } else { 0.0 });
        out
    }

    #[test]
    fn speech_is_in_the_middle_and_sides_stay_on_their_side() {
        let of = |c| alone(&FILM, 2, c);
        assert!(of(0)[0] == of(0)[1] && of(0)[0] > 0.2);
        assert!(of(1)[0] > 0.29 && of(1)[1] == 0.0);
        assert!(of(4)[1] > 0.2 && of(4)[0] == 0.0);
        assert_eq!(of(5), [0.0, 0.0]);
    }

    #[test]
    fn every_channel_has_its_speaker() {
        for (channel, speaker) in [(0, 2), (1, 0), (2, 1), (3, 4), (4, 5), (5, 3)] {
            let mut want = vec![0.0; 6];
            want[speaker] = 0.5;
            assert_eq!(alone(&FILM, 6, channel), want);
        }
        // Eight speakers: what is beside the listener is not behind them.
        assert_eq!(alone(&FILM, 8, 3), [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.5, 0.0]);
        // Files call it "back" as well when there is nothing else.
        assert_eq!(alone(&[Left, Right, BackLeft, BackRight], 6, 3), [0.0, 0.0, 0.0, 0.0, 0.0, 0.5]);
        assert_eq!(alone(&[Left, Right, BackLeft, BackRight], 4, 2), [0.0, 0.0, 0.5 * LEVEL, 0.0]);
        // Eight channels on six speakers.
        let all = Speakers::of(8).places();
        assert_eq!(alone(all, 6, 4), [0.0, 0.0, 0.0, 0.0, 0.5 * HALF, 0.0]);
        assert_eq!(alone(all, 6, 6), [0.0, 0.0, 0.0, 0.0, 0.5, 0.0]);
        for c in 0..8 {
            assert_eq!(alone(all, 8, c).iter().position(|s| *s == 0.5), Some(c));
        }
    }

    #[test]
    fn everything_at_once_does_not_clip() {
        let mut out = Vec::new();
        mix(&mut out, &[Left, Centre, SideLeft, Back], Speakers::STEREO, 1, |_, _| 1.0);
        assert!(out[0] > 0.9 && out[0] <= 1.0, "{out:?}");
        // Alone in a speaker a channel is left as it is.
        out.clear();
        mix(&mut out, &FILM, Speakers::of(6), 1, |_, _| 0.99);
        assert_eq!(out, [0.99; 6]);
    }
}
