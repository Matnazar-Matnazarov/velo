//! Many channels to two. Every decoder says where its channels stand; here
//! they are added up for a pair of speakers or headphones.

use crate::output::bend;

/// How loud a channel is on the left and on the right.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place(f32, f32);

impl Place {
    pub const LEFT: Self = Self(1.0, 0.0);
    pub const RIGHT: Self = Self(0.0, 1.0);
    /// Speech; heard from both at -3 dB each.
    pub const CENTRE: Self = Self(0.707, 0.707);
    pub const SIDE_LEFT: Self = Self(0.707, 0.0);
    pub const SIDE_RIGHT: Self = Self(0.0, 0.707);
    /// One speaker behind.
    pub const BACK: Self = Self(0.5, 0.5);
    /// Low effects are an addition for a subwoofer: small speakers would only
    /// distort.
    pub const LFE: Self = Self(0.0, 0.0);
}

/// Room for the centre and the sides beside the front.
const LEVEL: f32 = 1.0 / 1.707;

/// Adds `frames` moments to `out`, left and right; `at(channel, frame)` gives
/// a sample. Peaks of several channels at once are bent, not cut off.
pub fn stereo(out: &mut Vec<f32>, places: &[Place], frames: usize, at: impl Fn(usize, usize) -> f32) {
    out.reserve(frames * 2);
    for i in 0..frames {
        let (mut l, mut r) = (0.0, 0.0);
        for (c, p) in places.iter().enumerate() {
            let s = at(c, i);
            l += s * p.0;
            r += s * p.1;
        }
        out.extend([bend(l * LEVEL), bend(r * LEVEL)]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speech_is_in_the_middle_and_sides_stay_on_their_side() {
        let places = [Place::CENTRE, Place::LEFT, Place::RIGHT, Place::SIDE_LEFT, Place::SIDE_RIGHT, Place::LFE];
        let alone = |c: usize| {
            let mut out = Vec::new();
            stereo(&mut out, &places, 1, |channel, _| if channel == c { 0.5 } else { 0.0 });
            (out[0], out[1])
        };
        let (l, r) = alone(0);
        assert!(l == r && l > 0.2);
        assert!(alone(1).0 > 0.29 && alone(1).1 == 0.0);
        assert!(alone(4).1 > 0.2 && alone(4).0 == 0.0);
        assert_eq!(alone(5), (0.0, 0.0));
    }

    #[test]
    fn everything_at_once_does_not_clip() {
        let mut out = Vec::new();
        let places = [Place::LEFT, Place::CENTRE, Place::SIDE_LEFT, Place::BACK];
        stereo(&mut out, &places, 1, |_, _| 1.0);
        assert!(out[0] > 0.9 && out[0] <= 1.0, "{out:?}");
    }
}
