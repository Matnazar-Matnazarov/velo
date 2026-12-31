//! Pitch-preserving time stretch (WSOLA) for playback speed.
//!
//! Output is cut from the input in overlapping segments. Each new segment
//! starts near where the speed says it should, at the offset whose waveform
//! best matches what the previous segment would have continued with, and
//! the two are cross-faded. Voices keep their pitch at 0.5x..3x.

/// Segment overlap, in milliseconds. Also the output hop.
const OVERLAP_MS: u32 = 15;
/// How far a segment may move to find a matching waveform.
const SEARCH_MS: u32 = 8;
/// Correlation looks at every n-th frame: plenty for matching, far cheaper.
const DECIMATE: usize = 4;

pub struct Stretch {
    speed: f64,
    channels: usize,
    /// Overlap length L in frames.
    overlap: usize,
    search: usize,
    /// Interleaved input not yet consumed; frame 0 is `base`.
    input: Vec<f32>,
    /// Nominal analysis position, in frames from the start of `input`.
    pos: f64,
    /// The L frames that naturally follow the last emitted segment.
    tail: Option<Vec<f32>>,
    window: Vec<f32>,
}

impl Stretch {
    pub fn new(rate: u32, channels: usize) -> Self {
        let overlap = (rate * OVERLAP_MS / 1000).max(16) as usize;
        let window = (0..overlap).map(|i| 0.5 - 0.5 * (std::f32::consts::PI * (i as f32 + 0.5) / overlap as f32).cos()).collect();
        Self {
            speed: 1.0,
            channels: channels.max(1),
            overlap,
            search: (rate * SEARCH_MS / 1000) as usize,
            input: Vec::new(),
            pos: 0.0,
            tail: None,
            window,
        }
    }

    pub fn speed(&self) -> f64 {
        self.speed
    }

    /// Changes the speed; buffered input is dropped, as after a seek.
    pub fn set_speed(&mut self, speed: f64) {
        self.speed = speed.clamp(0.25, 4.0);
        self.reset();
    }

    pub fn reset(&mut self) {
        self.input.clear();
        self.pos = 0.0;
        self.tail = None;
    }

    /// Input frames whose sound has not come out yet.
    pub fn held(&self) -> f64 {
        self.frames() as f64 - self.pos
    }

    fn frames(&self) -> usize {
        self.input.len() / self.channels
    }

    /// The frame from `lo` to `hi` where the input is most like `tail`: looked
    /// for in steps first, then around the best of them.
    fn best_match(&self, tail: &[f32], lo: usize, hi: usize) -> usize {
        let ch = self.channels;
        let mono = |x: &[f32]| -> Vec<f32> { x.chunks_exact(ch).map(|f| f.iter().sum()).collect() };
        let tail: Vec<f32> = mono(tail).into_iter().step_by(DECIMATE).collect();
        let input = mono(&self.input[lo * ch..(hi + self.overlap) * ch]);
        let best = |places: &mut dyn Iterator<Item = usize>| {
            places.map(|at| (score(&tail, &input[at..]), at)).max_by(|a, b| a.0.total_cmp(&b.0)).map_or(0, |b| b.1)
        };
        let near = best(&mut (0..=hi - lo).step_by(DECIMATE));
        lo + best(&mut (near.saturating_sub(DECIMATE - 1)..=(near + DECIMATE - 1).min(hi - lo)))
    }

    /// Feeds interleaved samples and returns what can be produced so far.
    pub fn process(&mut self, samples: &[f32]) -> Vec<f32> {
        if (self.speed - 1.0).abs() < 1e-3 {
            return samples.to_vec();
        }
        self.input.extend_from_slice(samples);
        let (ch, l, s) = (self.channels, self.overlap, self.search);
        let mut out = Vec::with_capacity((samples.len() as f64 / self.speed) as usize + l * ch);
        loop {
            let nominal = self.pos.round() as usize;
            // Need the whole search range plus a segment and its tail.
            if nominal + s + 2 * l > self.frames() {
                break;
            }
            let start = match &self.tail {
                None => {
                    out.extend_from_slice(&self.input[nominal * ch..(nominal + l) * ch]);
                    nominal
                }
                Some(tail) => {
                    let lo = nominal.saturating_sub(s);
                    let best = self.best_match(tail, lo, nominal + s);
                    for i in 0..l {
                        let w = self.window[i];
                        for c in 0..ch {
                            out.push(tail[i * ch + c] * (1.0 - w) + self.input[(best + i) * ch + c] * w);
                        }
                    }
                    best
                }
            };
            self.tail = Some(self.input[(start + l) * ch..(start + 2 * l) * ch].to_vec());
            self.pos += l as f64 * self.speed;
            // Drop input nothing can reach any more.
            let keep_from = (self.pos as usize).saturating_sub(s);
            if keep_from > 0 {
                self.input.drain(..keep_from * ch);
                self.pos -= keep_from as f64;
            }
        }
        out
    }
}

/// How alike the decimated `tail` and `input` are, whatever their loudness.
fn score(tail: &[f32], input: &[f32]) -> f32 {
    let (mut dot, mut energy) = (0.0f32, 1e-9f32);
    for (a, b) in tail.iter().zip(input.iter().step_by(DECIMATE)) {
        dot += a * b;
        energy += b * b;
    }
    dot / energy.sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(freq: f32, rate: u32, secs: f32) -> Vec<f32> {
        (0..(rate as f32 * secs) as usize).map(|i| (i as f32 * freq * std::f32::consts::TAU / rate as f32).sin()).collect()
    }

    /// Zero crossings per second, a rough pitch estimate.
    fn pitch(x: &[f32], rate: u32) -> f32 {
        let z = x.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        z as f32 * rate as f32 / x.len() as f32
    }

    #[test]
    fn length_scales_and_pitch_stays() {
        for speed in [0.5, 1.5, 2.0] {
            let mut s = Stretch::new(48000, 1);
            s.set_speed(speed);
            let input = tone(440.0, 48000, 3.0);
            let mut out = Vec::new();
            for chunk in input.chunks(1024) {
                out.extend(s.process(chunk));
            }
            let want = input.len() as f64 / speed;
            let ratio = out.len() as f64 / want;
            assert!((0.95..1.02).contains(&ratio), "speed {speed}: length ratio {ratio}");
            let p = pitch(&out, 48000);
            assert!((p - 440.0).abs() < 8.0, "speed {speed}: pitch {p}");
        }
    }

    /// Segments are joined where the waves fit: no dips or bumps in a tone.
    #[test]
    fn joins_are_smooth() {
        for (speed, freq) in [(1.5, 110.0), (2.0, 700.0), (0.75, 1900.0)] {
            let mut s = Stretch::new(48000, 1);
            s.set_speed(speed);
            let out = s.process(&tone(freq, 48000, 1.0));
            for (i, w) in out[720..].as_chunks::<720>().0.iter().enumerate() {
                let rms = (w.iter().map(|x| x * x).sum::<f32>() / 720.0).sqrt();
                assert!((rms - std::f32::consts::FRAC_1_SQRT_2).abs() < 0.06, "{freq} Hz at {speed}: {rms} in part {i}");
            }
        }
    }

    #[test]
    fn unity_is_passthrough() {
        let mut s = Stretch::new(48000, 2);
        assert_eq!(s.process(&[0.1, 0.2, 0.3, 0.4]), [0.1, 0.2, 0.3, 0.4]);
    }
}
