//! Change of the sample rate, for devices that do not take that of the file.
//!
//! A band-limited (windowed sinc) filter: mixing neighbouring samples would be
//! simpler, but dulls the treble and adds tones that were never there. Packets
//! are one continuous sound here; the position within it is a whole number, so
//! that not a sample is gained or lost however long it plays.

/// Positions between two samples the filter is worked out for.
const PHASES: usize = 256;
/// Samples looked at on each side, when the rate goes up.
const REACH: usize = 16;
/// Products added up side by side, which processors do at once.
const LANES: usize = 8;

pub struct Resampler {
    from: u32,
    to: u32,
    /// Samples looked at on each side.
    reach: usize,
    /// `2 * reach` weights for each of the phases, and for one more at the end.
    weights: Vec<f32>,
    /// The weights in between two phases.
    blend: Vec<f32>,
    /// Input that is still needed, every channel by itself.
    input: Vec<Vec<f32>>,
    /// Where the next output frame lies: a frame of `input` and `part / to` of
    /// the way to the next one.
    at: usize,
    part: u32,
}

impl Resampler {
    pub fn new(from: u32, to: u32, channels: usize) -> Self {
        let (from, to) = (from.max(1), to.max(1));
        // Going down, everything the new rate cannot hold has to go.
        let ratio = (to as f64 / from as f64).min(1.0);
        let reach = ((REACH as f64 / ratio).ceil() as usize).next_multiple_of(LANES / 2);
        let cutoff = ratio * 0.95;
        let taps = 2 * reach;
        let mut weights = Vec::with_capacity((PHASES + 1) * taps);
        for phase in 0..=PHASES {
            let start = weights.len();
            for tap in 0..taps {
                let x = tap as f64 - (reach - 1) as f64 - phase as f64 / PHASES as f64;
                weights.push((cutoff * sinc(cutoff * x) * window(x / reach as f64)) as f32);
            }
            // Silence and steady levels come out exactly as they went in.
            let sum: f32 = weights[start..].iter().sum();
            weights[start..].iter_mut().for_each(|w| *w /= sum);
        }
        let input = vec![Vec::new(); channels.max(1)];
        let mut new = Self { from, to, reach, weights, blend: vec![0.0; taps], input, at: 0, part: 0 };
        new.reset();
        new
    }

    /// Whether it does what is asked for here.
    pub fn is(&self, from: u32, channels: usize) -> bool {
        (self.from, self.input.len()) == (from, channels)
    }

    /// Starts anew, as after a seek.
    pub fn reset(&mut self) {
        self.at = self.reach - 1;
        self.part = 0;
        for input in &mut self.input {
            input.clear();
            input.resize(self.at, 0.0);
        }
    }

    /// Input frames whose sound has not come out yet.
    pub fn held(&self) -> f64 {
        self.input[0].len() as f64 - self.at as f64 - self.part as f64 / self.to as f64
    }

    /// Feeds interleaved samples and returns what can be produced so far.
    pub fn process(&mut self, samples: &[f32]) -> Vec<f32> {
        let (ch, taps) = (self.input.len(), 2 * self.reach);
        for (c, input) in self.input.iter_mut().enumerate() {
            input.extend(samples.iter().skip(c).step_by(ch));
        }
        let frames = self.input[0].len();
        let mut out = Vec::with_capacity((samples.len() as u64 * self.to as u64 / self.from as u64) as usize + 2 * ch);
        while self.at + self.reach < frames {
            let phase = self.part as f32 / self.to as f32 * PHASES as f32;
            let (row, mix) = (phase as usize, phase.fract());
            let (a, b) = self.weights[row * taps..(row + 2) * taps].split_at(taps);
            for ((w, a), b) in self.blend.iter_mut().zip(a).zip(b) {
                *w = a + (b - a) * mix;
            }
            let first = self.at + 1 - self.reach;
            out.extend(self.input.iter().map(|x| dot(&x[first..first + taps], &self.blend)));
            let part = self.part as u64 + self.from as u64;
            self.at += (part / self.to as u64) as usize;
            self.part = (part % self.to as u64) as u32;
        }
        // The next frame may lie beyond what has come in so far.
        let done = (self.at + 1 - self.reach).min(frames);
        for input in &mut self.input {
            input.drain(..done);
        }
        self.at -= done;
        out
    }
}

/// Sum of the products; the length of both is a multiple of `LANES`.
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut sums = [0.0f32; LANES];
    for (a, b) in a.as_chunks::<LANES>().0.iter().zip(b.as_chunks::<LANES>().0) {
        for i in 0..LANES {
            sums[i] += a[i] * b[i];
        }
    }
    sums.iter().sum()
}

fn sinc(x: f64) -> f64 {
    let x = x * std::f64::consts::PI;
    if x.abs() < 1e-9 { 1.0 } else { x.sin() / x }
}

/// Kaiser window: fades the filter out towards its ends (`x` = -1..1), with
/// what it lets through by mistake about 90 dB down.
fn window(x: f64) -> f64 {
    const BETA: f64 = 9.0;
    let bessel = |x: f64| {
        let (mut sum, mut term) = (1.0, 1.0);
        for k in 1..32 {
            term *= (x / 2.0 / k as f64).powi(2);
            sum += term;
        }
        sum
    };
    bessel(BETA * (1.0 - x * x).max(0.0).sqrt()) / bessel(BETA)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(freq: f64, rate: u32, frames: usize) -> Vec<f32> {
        (0..frames).map(|i| (i as f64 * freq * std::f64::consts::TAU / rate as f64).sin() as f32 * 0.5).collect()
    }

    /// Strength of one frequency in `x`, 0.5 for a tone of `tone`.
    fn level(x: &[f32], freq: f64, rate: u32) -> f64 {
        let (mut re, mut im) = (0.0, 0.0);
        for (i, s) in x.iter().enumerate() {
            let a = i as f64 * freq * std::f64::consts::TAU / rate as f64;
            let w = 1.0 - (std::f64::consts::TAU * i as f64 / x.len() as f64).cos();
            re += *s as f64 * w * a.cos();
            im += *s as f64 * w * a.sin();
        }
        2.0 * re.hypot(im) / x.len() as f64
    }

    /// Ten minutes of packets neither gain nor lose a sample.
    #[test]
    fn length_is_exact_whatever_the_packets() {
        let mut r = Resampler::new(44_100, 48_000, 1);
        let packet = [0.0f32; 1024];
        let (mut fed, mut out) = (0u64, 0u64);
        for i in 0..26_000 {
            let n = if i % 7 == 0 { 311 } else { 1024 };
            fed += n as u64;
            out += r.process(&packet[..n]).len() as u64;
        }
        let covered = fed as f64 - r.held();
        assert!((out as f64 - covered * 48_000.0 / 44_100.0).abs() < 1e-3, "{out} frames for {covered}");
        assert!(r.held() <= REACH as f64 + 1.0);
    }

    #[test]
    fn packets_join_without_a_seam() {
        let whole = tone(997.0, 44_100, 8192);
        let at_once = Resampler::new(44_100, 48_000, 1).process(&whole);
        let mut r = Resampler::new(44_100, 48_000, 1);
        let cut: Vec<f32> = whole.chunks(333).flat_map(|c| r.process(c)).collect();
        assert!(cut == at_once, "{} and {} samples", cut.len(), at_once.len());
    }

    #[test]
    fn tones_keep_their_pitch_and_strength() {
        for (from, to) in [(44_100, 48_000), (48_000, 44_100), (96_000, 48_000), (22_050, 48_000), (8_000, 44_100)] {
            for share in [0.05, 0.35] {
                let freq = share * from.min(to) as f64;
                let out = Resampler::new(from, to, 1).process(&tone(freq, from, from as usize / 2));
                let got = level(&out[2000..], freq, to);
                assert!((got - 0.5).abs() < 0.01, "{freq} Hz, {from} to {to}: {got}");
            }
        }
    }

    #[test]
    fn what_the_new_rate_cannot_hold_is_gone() {
        // 30 kHz would come back as 18 kHz at 48 kHz.
        let out = Resampler::new(96_000, 48_000, 1).process(&tone(30_000.0, 96_000, 48_000));
        let ghost = level(&out[1000..], 18_000.0, 48_000);
        assert!(ghost < 1e-4, "{ghost}");
    }

    #[test]
    fn channels_stay_apart() {
        let stereo: Vec<f32> = (0..4000).flat_map(|_| [0.25, -0.5]).collect();
        let out = Resampler::new(44_100, 48_000, 2).process(&stereo);
        for f in out[200..out.len() - 200].chunks(2) {
            assert!((f[0] - 0.25).abs() < 1e-4 && (f[1] + 0.5).abs() < 1e-4, "{f:?}");
        }
    }
}
