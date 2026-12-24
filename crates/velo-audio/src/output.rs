//! Audio device output and the playback clock derived from it.
//!
//! The decode thread pushes samples through an [`AudioSink`]; the device
//! callback pulls them. The callback also records which media time is
//! reaching the speakers, and that is the master clock video follows.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SizedSample};
use velo_core::{Error, Micros, Result};

use crate::stretch::Stretch;

/// Device-side buffer: enough to ride out scheduling hiccups, small enough
/// that a seek or pause is heard at once.
const BUFFER: Duration = Duration::from_millis(500);

struct Ring {
    samples: VecDeque<f32>,
    /// Media time of the first sample in `samples`, if known.
    head_pts: Option<Micros>,
    /// Bumped by every clear, so a blocked writer can tell it was interrupted.
    epoch: u64,
}

#[derive(Clone, Copy)]
struct ClockSample {
    /// Media time reaching the speakers at `at`.
    pos: Micros,
    at: Instant,
    /// Media time at which buffered audio runs out; the clock never passes it.
    limit: Micros,
    /// Playback speed: media time per wall-clock time.
    speed: f64,
}

struct Shared {
    ring: Mutex<Ring>,
    space: Condvar,
    capacity: usize,
    rate: u32,
    channels: usize,
    volume: AtomicU32,
    paused: AtomicBool,
    interrupted: AtomicBool,
    clock: Mutex<Option<ClockSample>>,
    /// Playback speed as f32 bits.
    speed: AtomicU32,
    stretch: Mutex<Stretch>,
    /// Samples asked for by the last device callback.
    last_request: AtomicU32,
    /// Trace-level meter: (since, frames asked, frames with sound).
    meter: Mutex<(Instant, usize, usize)>,
}

/// Twice as loud as recorded.
pub const MAX_VOLUME: f32 = 2.0;

/// `s` at volume `v`. Above 100 % peaks are bent instead of cut off, which
/// would crackle; quiet sound is amplified in full.
fn louder(s: f32, v: f32) -> f32 {
    const KNEE: f32 = 0.7;
    let x = s * v;
    if v <= 1.0 || x.abs() <= KNEE {
        return x;
    }
    let over = (x.abs() - KNEE) / (1.0 - KNEE);
    (KNEE + (1.0 - KNEE) * over.tanh()).copysign(x)
}

impl Shared {
    fn speed(&self) -> f64 {
        f32::from_bits(self.speed.load(Ordering::Relaxed)) as f64
    }

    /// Media time covered by `frames` device frames at the current speed.
    fn frames_to_us(&self, frames: usize) -> Micros {
        ((frames as f64) * 1_000_000.0 * self.speed() / self.rate as f64) as Micros
    }

    fn fill<T: SizedSample + FromSample<f32>>(&self, out: &mut [T], playback_delay: Duration) {
        let n = out.len() as u32;
        if self.last_request.swap(n, Ordering::Relaxed) != n {
            log::debug!("audio callback: {} frames, delay {:?}", n as usize / self.channels, playback_delay);
        }
        let vol = f32::from_bits(self.volume.load(Ordering::Relaxed));
        let paused = self.paused.load(Ordering::Relaxed);
        let mut ring = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        let start_pts = ring.head_pts;
        let mut taken = 0;
        if !paused {
            let n = out.len().min(ring.samples.len());
            for (o, s) in out.iter_mut().zip(ring.samples.drain(..n)) {
                *o = T::from_sample(louder(s, vol));
                taken += 1;
            }
        }
        for o in &mut out[taken..] {
            *o = T::from_sample(0.0f32);
        }
        let frames = taken / self.channels;
        if log::log_enabled!(log::Level::Trace) {
            let mut m = self.meter.lock().unwrap_or_else(|e| e.into_inner());
            m.1 += out.len() / self.channels;
            m.2 += frames;
            if m.0.elapsed() >= Duration::from_secs(1) {
                log::trace!("device pulled {} frames/s, {} with sound, ring {} frames", m.1, m.2, ring.samples.len() / self.channels);
                *m = (Instant::now(), 0, 0);
            }
        }
        if let Some(p) = ring.head_pts.as_mut() {
            *p += self.frames_to_us(frames);
        }
        let remaining = self.frames_to_us(ring.samples.len() / self.channels);
        let end_pts = ring.head_pts;
        drop(ring);
        if taken > 0 {
            self.space.notify_one();
        }
        if let (Some(pos), Some(end)) = (start_pts, end_pts)
            && frames > 0
        {
            *self.clock.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(ClockSample { pos, at: Instant::now() + playback_delay, limit: end + remaining, speed: self.speed() });
        }
    }
}

/// Producer side, used by the decode thread.
#[derive(Clone)]
pub struct AudioSink(Arc<Shared>);

pub enum Push {
    Done,
    /// A seek or stop cleared the buffer while waiting; drop the rest.
    Interrupted,
}

impl AudioSink {
    /// Queues samples (interleaved, `src_channels` per frame, `src_rate` Hz)
    /// starting at media time `pts`, blocking while the buffer is full.
    pub fn push(&self, samples: &[f32], src_channels: usize, src_rate: u32, pts: Micros) -> Push {
        let s = &self.0;
        let mut converted = convert(samples, src_channels.max(1), s.channels, src_rate, s.rate);
        if (s.speed() - 1.0).abs() > 1e-3 {
            converted = s.stretch.lock().unwrap_or_else(|e| e.into_inner()).process(&converted);
        }
        let mut data = converted.as_slice();
        let mut ring = s.ring.lock().unwrap_or_else(|e| e.into_inner());
        let epoch = ring.epoch;
        if ring.head_pts.is_none() {
            ring.head_pts = Some(pts);
        }
        while !data.is_empty() {
            if ring.epoch != epoch || s.interrupted.load(Ordering::Relaxed) {
                return Push::Interrupted;
            }
            let room = s.capacity.saturating_sub(ring.samples.len());
            if room == 0 {
                ring = s.space.wait(ring).unwrap_or_else(|e| e.into_inner());
                continue;
            }
            let n = room.min(data.len());
            ring.samples.extend(&data[..n]);
            data = &data[n..];
        }
        Push::Done
    }

    /// Free room in the buffer, in device frames.
    pub fn room_frames(&self) -> usize {
        let s = &self.0;
        let ring = s.ring.lock().unwrap_or_else(|e| e.into_inner());
        s.capacity.saturating_sub(ring.samples.len()) / s.channels
    }

    /// Device frames that `frames` source frames at `rate` Hz will take.
    pub fn frames_needed(&self, frames: usize, rate: u32) -> usize {
        let s = &self.0;
        let speed = s.speed().max(0.25);
        ((frames as f64 * s.rate as f64 / rate.max(1) as f64) / speed).ceil() as usize + 64
    }

    /// Empties the buffer (seek). The next push sets the media time again.
    pub fn clear(&self) {
        let s = &self.0;
        let mut ring = s.ring.lock().unwrap_or_else(|e| e.into_inner());
        ring.samples.clear();
        ring.head_pts = None;
        ring.epoch += 1;
        drop(ring);
        s.stretch.lock().unwrap_or_else(|e| e.into_inner()).reset();
        *s.clock.lock().unwrap_or_else(|e| e.into_inner()) = None;
        s.space.notify_all();
    }

    /// Wakes a blocked `push` for good (shutdown).
    pub fn interrupt(&self) {
        self.0.interrupted.store(true, Ordering::Relaxed);
        self.0.space.notify_all();
    }
}

/// Device side; owns the stream and must stay on the thread that made it.
pub struct AudioOutput {
    stream: cpal::Stream,
    shared: Arc<Shared>,
    /// Whether the device stream is running (ALSA refuses to pause a stream
    /// that never started).
    running: std::cell::Cell<bool>,
}

impl AudioOutput {
    /// Opens the default device, at `rate` Hz if it accepts that (no resampling).
    pub fn open(rate: u32) -> Result<Self> {
        let host = cpal::default_host();
        let device = host.default_output_device().ok_or_else(|| Error::Unsupported("no audio device".into()))?;
        let def = device.default_output_config().map_err(|e| Error::Unsupported(format!("audio device: {e}")))?;
        let channels = def.channels().clamp(1, 2);
        let fmt = def.sample_format();
        let try_rate = |r: u32| -> Result<(cpal::Stream, Arc<Shared>)> {
            let config = cpal::StreamConfig { channels, sample_rate: r, buffer_size: cpal::BufferSize::Fixed(r / 20) };
            let shared = Arc::new(Shared {
                ring: Mutex::new(Ring { samples: VecDeque::new(), head_pts: None, epoch: 0 }),
                space: Condvar::new(),
                capacity: (r as usize * channels as usize) * BUFFER.as_millis() as usize / 1000,
                rate: r,
                channels: channels as usize,
                volume: AtomicU32::new(1.0f32.to_bits()),
                paused: AtomicBool::new(true),
                interrupted: AtomicBool::new(false),
                clock: Mutex::new(None),
                speed: AtomicU32::new(1.0f32.to_bits()),
                stretch: Mutex::new(Stretch::new(r, channels as usize)),
                last_request: AtomicU32::new(0),
                meter: Mutex::new((Instant::now(), 0, 0)),
            });
            let stream = match fmt {
                cpal::SampleFormat::I16 => build::<i16>(&device, &config, shared.clone()),
                cpal::SampleFormat::U16 => build::<u16>(&device, &config, shared.clone()),
                cpal::SampleFormat::I32 => build::<i32>(&device, &config, shared.clone()),
                _ => build::<f32>(&device, &config, shared.clone()),
            }?;
            Ok((stream, shared))
        };
        let (stream, shared) = match try_rate(rate) {
            Ok(x) => x,
            Err(e) => {
                log::info!("audio: {rate} Hz not accepted ({e}), resampling to {} Hz", def.sample_rate());
                try_rate(def.sample_rate())?
            }
        };
        Ok(Self { stream, shared, running: std::cell::Cell::new(false) })
    }

    pub fn sink(&self) -> AudioSink {
        AudioSink(self.shared.clone())
    }

    pub fn set_paused(&self, paused: bool) {
        self.shared.paused.store(paused, Ordering::Relaxed);
        // A paused stream costs nothing: the sound server stops calling us.
        if paused == !self.running.get() {
            // Already in that state.
        } else {
            let r = if paused { self.stream.pause() } else { self.stream.play() };
            match r {
                Ok(()) => self.running.set(!paused),
                Err(e) => log::warn!("audio: {e}"),
            }
        }
        if paused {
            // Freeze the clock where the sound stopped.
            let mut c = self.shared.clock.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(s) = c.as_mut() {
                s.pos = position_of(s);
                s.at = Instant::now();
                s.limit = s.pos;
            }
        }
    }

    /// Sets the playback speed. Buffered audio keeps its old timing, so the
    /// caller should seek to the current position afterwards.
    pub fn set_speed(&self, speed: f64) {
        self.shared.speed.store((speed as f32).to_bits(), Ordering::Relaxed);
        self.shared.stretch.lock().unwrap_or_else(|e| e.into_inner()).set_speed(speed);
    }

    pub fn set_volume(&self, v: f32) {
        self.shared.volume.store(v.clamp(0.0, MAX_VOLUME).to_bits(), Ordering::Relaxed);
    }

    /// Media time at which the sound queued so far ends.
    pub fn queued_until(&self) -> Option<Micros> {
        let ring = self.shared.ring.lock().unwrap_or_else(|e| e.into_inner());
        ring.head_pts.map(|p| p + self.shared.frames_to_us(ring.samples.len() / self.shared.channels))
    }

    /// Media time now reaching the speakers, once sound has started.
    pub fn position(&self) -> Option<Micros> {
        let c = *self.shared.clock.lock().unwrap_or_else(|e| e.into_inner());
        let c = c?;
        if self.shared.paused.load(Ordering::Relaxed) {
            return Some(c.pos);
        }
        Some(position_of(&c))
    }
}

fn position_of(c: &ClockSample) -> Micros {
    let now = Instant::now();
    let pos = if now >= c.at {
        c.pos + ((now - c.at).as_micros() as f64 * c.speed) as Micros
    } else {
        c.pos - ((c.at - now).as_micros() as f64 * c.speed) as Micros
    };
    pos.min(c.limit)
}

fn build<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    shared: Arc<Shared>,
) -> Result<cpal::Stream> {
    device
        .build_output_stream::<T, _, _>(
            *config,
            move |out: &mut [T], info: &cpal::OutputCallbackInfo| {
                let ts = info.timestamp();
                let delay = ts.playback.checked_duration_since(ts.callback).unwrap_or_default();
                shared.fill(out, delay);
            },
            |e| log::warn!("audio stream: {e}"),
            None,
        )
        .map_err(|e| Error::Unsupported(format!("audio stream: {e}")))
}

/// Channel mapping and (linear) rate conversion to the device format.
fn convert(src: &[f32], sc: usize, dc: usize, sr: u32, dr: u32) -> Vec<f32> {
    let frames = src.len() / sc;
    let mut mapped = Vec::with_capacity(frames * dc);
    for f in src.chunks_exact(sc) {
        match (sc, dc) {
            (a, b) if a == b => mapped.extend_from_slice(f),
            (1, _) => mapped.extend(std::iter::repeat_n(f[0], dc)),
            (_, 1) => mapped.push(f.iter().sum::<f32>() / sc as f32),
            (2, _) => mapped.extend_from_slice(&f[..2]),
            _ => {
                // 5.1 / 7.1 (L R C LFE BL BR ...) to stereo, centre and surrounds at -3 dB.
                let c = f.get(2).copied().unwrap_or(0.0) * 0.707;
                let (bl, br) = (f.get(4).copied().unwrap_or(0.0) * 0.707, f.get(5).copied().unwrap_or(0.0) * 0.707);
                let k = 1.0 / 1.707;
                mapped.push((f[0] + c + bl) * k);
                mapped.push((f[1] + c + br) * k);
            }
        }
    }
    if sr == dr || sr == 0 {
        return mapped;
    }
    let out_frames = (frames as u64 * dr as u64 / sr as u64) as usize;
    let step = sr as f64 / dr as f64;
    let mut out = Vec::with_capacity(out_frames * dc);
    for i in 0..out_frames {
        let x = i as f64 * step;
        let i0 = x as usize;
        let i1 = (i0 + 1).min(frames.saturating_sub(1));
        let t = (x - i0 as f64) as f32;
        for ch in 0..dc {
            let a = mapped[i0 * dc + ch];
            let b = mapped[i1 * dc + ch];
            out.push(a + (b - a) * t);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn louder_never_clips_and_never_folds() {
        assert_eq!((louder(0.5, 1.0), louder(1.0, 1.0), louder(-0.8, 0.5)), (0.5, 1.0, -0.4));
        assert_eq!(louder(0.2, 2.0), 0.4);
        let mut last = -1.0f32;
        for i in -1000..=1000 {
            let y = louder(i as f32 / 1000.0, 2.0);
            assert!(y.abs() <= 1.0 && y >= last, "{i}: {y} after {last}");
            last = y;
        }
        // The bend starts without a step.
        assert!((louder(0.3501, 2.0) - louder(0.3499, 2.0)).abs() < 1e-3);
    }

    #[test]
    fn mono_to_stereo_and_downmix() {
        assert_eq!(convert(&[0.5, -0.5], 1, 2, 48000, 48000), [0.5, 0.5, -0.5, -0.5]);
        let six = [1.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        let st = convert(&six, 6, 2, 48000, 48000);
        assert!((st[0] - 1.0 / 1.707).abs() < 1e-4 && st[1] == 0.0);
    }

    #[test]
    fn resample_keeps_duration() {
        let src = vec![0.0f32; 44100 * 2];
        let out = convert(&src, 2, 2, 44100, 48000);
        assert_eq!(out.len(), 48000 * 2);
    }

    #[test]
    fn clock_never_passes_buffered_audio() {
        let c = ClockSample { pos: 1_000_000, at: Instant::now() - Duration::from_secs(5), limit: 1_200_000, speed: 1.0 };
        assert_eq!(position_of(&c), 1_200_000);
    }
}
