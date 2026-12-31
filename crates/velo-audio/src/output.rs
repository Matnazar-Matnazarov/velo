//! Audio device output and the playback clock derived from it.
//!
//! The decode thread pushes samples through an [`AudioSink`]; the device
//! callback pulls them. The callback also records which media time is
//! reaching the speakers, and that is the master clock video follows. It comes
//! from the times written in the file, packet by packet, so it stays right
//! however long playback lasts and whatever the file leaves out.

use std::collections::VecDeque;
use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SizedSample};
use velo_core::{Error, Micros, Result};

use crate::mix::{Speakers, mix};
use crate::resample::Resampler;
use crate::stretch::Stretch;

/// Device-side buffer: enough to ride out scheduling hiccups, small enough
/// that a seek or pause is heard at once.
const BUFFER: Duration = Duration::from_millis(500);

/// Times in files are rounded, often to milliseconds: smaller differences mean
/// nothing.
const ROUNDING: Micros = 2_000;
/// A pause in the sound longer than this is played as silence. In shorter ones
/// the clock takes the step, as the click would be worse.
const PAUSE: Micros = 40_000;

struct Ring {
    samples: VecDeque<f32>,
    /// Frames put in and taken out since the last clear.
    written: u64,
    played: u64,
    /// Frames, counted like the two above, and the media time each starts at.
    /// In between time runs on evenly. The first is at or before `played`.
    marks: VecDeque<(u64, Micros)>,
    /// Bumped by every clear, so a blocked writer can tell it was interrupted.
    epoch: u64,
}

impl Ring {
    /// Media time of a frame that has not been played yet; `None` before the
    /// first sound. `frame_us` is the media time one frame takes.
    fn time_of(&self, frame: u64, frame_us: f64) -> Option<Micros> {
        let i = self.marks.partition_point(|m| m.0 <= frame).checked_sub(1)?;
        let (from, pts) = self.marks[i];
        Some(pts + ((frame - from) as f64 * frame_us).round() as Micros)
    }

    /// Says that the next frame put in starts at `pts`.
    fn mark(&mut self, pts: Micros, frame_us: f64) {
        if self.time_of(self.written, frame_us).is_none_or(|t| (t - pts).abs() > ROUNDING) {
            self.marks.push_back((self.written, pts));
        }
    }
}

/// What happens to samples on their way to the device.
struct Shape {
    resampler: Option<Resampler>,
    stretch: Stretch,
}

impl Shape {
    fn reset(&mut self) {
        if let Some(r) = &mut self.resampler {
            r.reset();
        }
        self.stretch.reset();
    }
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
    shape: Mutex<Shape>,
    /// How long the device takes from here to the ear, in microseconds.
    delay: AtomicI64,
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
    if v <= 1.0 { s * v } else { bend(s * v) }
}

/// Keeps a sample within full scale; quiet ones stay as they are.
pub(crate) fn bend(x: f32) -> f32 {
    const KNEE: f32 = 0.7;
    if x.abs() <= KNEE {
        return x;
    }
    let over = (x.abs() - KNEE) / (1.0 - KNEE);
    (KNEE + (1.0 - KNEE) * over.tanh()).copysign(x)
}

impl Shared {
    fn new(rate: u32, channels: usize) -> Self {
        Self {
            ring: Mutex::new(Ring { samples: VecDeque::new(), written: 0, played: 0, marks: VecDeque::new(), epoch: 0 }),
            space: Condvar::new(),
            capacity: (rate as usize * channels) * BUFFER.as_millis() as usize / 1000,
            rate,
            channels,
            volume: AtomicU32::new(1.0f32.to_bits()),
            paused: AtomicBool::new(true),
            interrupted: AtomicBool::new(false),
            clock: Mutex::new(None),
            speed: AtomicU32::new(1.0f32.to_bits()),
            shape: Mutex::new(Shape { resampler: None, stretch: Stretch::new(rate, channels) }),
            delay: AtomicI64::new(0),
            last_request: AtomicU32::new(0),
            meter: Mutex::new((Instant::now(), 0, 0)),
        }
    }

    fn speed(&self) -> f64 {
        f32::from_bits(self.speed.load(Ordering::Relaxed)) as f64
    }

    /// Media time covered by a device frame at the current speed.
    fn frame_us(&self) -> f64 {
        1_000_000.0 * self.speed() / self.rate as f64
    }

    fn ring(&self) -> MutexGuard<'_, Ring> {
        self.ring.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn shape(&self) -> MutexGuard<'_, Shape> {
        self.shape.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Queues samples as the device takes them, starting at media time `pts`;
    /// waits while the buffer is full.
    fn queue(&self, mut data: &[f32], pts: Micros) -> Push {
        let mut ring = self.ring();
        let epoch = ring.epoch;
        ring.mark(pts, self.frame_us());
        while !data.is_empty() {
            if ring.epoch != epoch || self.interrupted.load(Ordering::Relaxed) {
                return Push::Interrupted;
            }
            let room = self.capacity.saturating_sub(ring.samples.len());
            if room == 0 {
                ring = self.space.wait(ring).unwrap_or_else(|e| e.into_inner());
                continue;
            }
            let n = room.min(data.len());
            ring.samples.extend(&data[..n]);
            ring.written += (n / self.channels) as u64;
            data = &data[n..];
        }
        Push::Done
    }

    fn fill<T: SizedSample + FromSample<f32>>(&self, out: &mut [T], playback_delay: Duration) {
        let n = out.len() as u32;
        if self.last_request.swap(n, Ordering::Relaxed) != n {
            log::debug!("audio callback: {} frames, delay {:?}", n as usize / self.channels, playback_delay);
        }
        let vol = f32::from_bits(self.volume.load(Ordering::Relaxed));
        let paused = self.paused.load(Ordering::Relaxed);
        self.delay.store(playback_delay.as_micros() as i64, Ordering::Relaxed);
        let mut ring = self.ring();
        let start = ring.time_of(ring.played, self.frame_us());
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
        ring.played += frames as u64;
        while ring.marks.get(1).is_some_and(|m| m.0 <= ring.played) {
            ring.marks.pop_front();
        }
        let end = ring.time_of(ring.written, self.frame_us());
        drop(ring);
        if taken > 0 {
            self.space.notify_one();
        }
        if let (Some(pos), Some(limit)) = (start, end)
            && frames > 0
        {
            *self.clock.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(ClockSample { pos, at: Instant::now() + playback_delay, limit, speed: self.speed() });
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
        let mut data = map_channels(samples, src_channels.max(1), s.channels);
        // What comes out now begins with what was held back before.
        let mut held = 0.0;
        let mut shape = s.shape();
        if src_rate != s.rate && src_rate != 0 {
            if !shape.resampler.as_ref().is_some_and(|r| r.is(src_rate, s.channels)) {
                shape.resampler = Some(Resampler::new(src_rate, s.rate, s.channels));
            }
            let r = shape.resampler.as_mut().expect("just made");
            held += r.held() / src_rate as f64;
            data = r.process(&data).into();
        }
        if (s.speed() - 1.0).abs() > 1e-3 {
            held += shape.stretch.held() / s.rate as f64;
            data = shape.stretch.process(&data).into();
        }
        drop(shape);
        s.queue(&data, pts - (held * 1e6) as Micros)
    }

    /// Plays silence up to `pts`, where the next sound starts, if there is a
    /// pause before it. `now` is what is being played while nothing is queued.
    /// `false` if there was no room for all of it: ask again later.
    pub fn bridge(&self, pts: Micros, now: Micros) -> bool {
        let s = &self.0;
        let frame_us = s.frame_us();
        let mut ring = s.ring();
        let queued = ring.time_of(ring.written, frame_us);
        let (from, allowed) = match queued {
            Some(end) if !ring.samples.is_empty() => (end, PAUSE),
            Some(end) => (end.max(now), PAUSE),
            // The start, which nobody hears as a gap: as exact as can be.
            None => (now, ROUNDING),
        };
        if pts - from <= allowed {
            return true;
        }
        let missing = ((pts - from) as f64 / frame_us).round() as usize;
        let n = missing.min(s.capacity.saturating_sub(ring.samples.len()) / s.channels);
        if n > 0 {
            ring.mark(from, frame_us);
            ring.samples.extend(std::iter::repeat_n(0.0, n * s.channels));
            ring.written += n as u64;
        }
        drop(ring);
        s.shape().reset();
        n == missing
    }

    /// What sound with more than two channels is to be mixed for.
    pub fn speakers(&self) -> Speakers {
        Speakers::of(self.0.channels)
    }

    /// How long the device takes from here to the ear.
    pub fn delay(&self) -> Micros {
        self.0.delay.load(Ordering::Relaxed)
    }

    /// Whether `frames` source frames at `rate` Hz go in without waiting.
    pub fn takes(&self, frames: usize, rate: u32) -> bool {
        let s = &self.0;
        let needed = (frames as f64 * s.rate as f64 / rate.max(1) as f64 / s.speed().max(0.25)) as usize + 64;
        let ring = s.ring();
        // More than fits at all goes in piece by piece.
        ring.samples.is_empty() || (s.capacity.saturating_sub(ring.samples.len())) / s.channels >= needed
    }

    /// Whether the device will soon have nothing to play.
    pub fn runs_low(&self) -> bool {
        let s = &self.0;
        s.ring().samples.len() < s.capacity / 3
    }

    /// Sleeps until the device has taken some sound, or `most` has passed.
    pub fn wait_for_room(&self, most: Duration) {
        let s = &self.0;
        let ring = s.ring();
        if !s.interrupted.load(Ordering::Relaxed) && !ring.samples.is_empty() {
            drop(s.space.wait_timeout(ring, most));
        }
    }

    /// Empties the buffer (seek). The next push sets the media time again.
    pub fn clear(&self) {
        let s = &self.0;
        let mut ring = s.ring();
        ring.samples.clear();
        ring.marks.clear();
        (ring.written, ring.played) = (0, 0);
        ring.epoch += 1;
        drop(ring);
        s.shape().reset();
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
    /// The device is gone and will not take any more sound.
    lost: Arc<AtomicBool>,
    /// Whether it was opened for sound with more than two channels. `None` if it
    /// has no more than two speakers, which makes no difference then.
    surround: Option<bool>,
}

impl AudioOutput {
    /// Opens the default device, at `rate` Hz if it accepts that (no resampling),
    /// for sound with this many channels: with more than two all speakers are
    /// used, else the system knows best what to do with two of them.
    /// `on_lost` is called once if it goes away, as when headphones are pulled
    /// out or the sound server ends; what is there then has to be opened anew.
    pub fn open(rate: u32, channels: u16, on_lost: impl Fn() + Send + Sync + 'static) -> Result<Self> {
        let lost = Arc::new(AtomicBool::new(false));
        let on_lost = Arc::new(on_lost);
        let host = cpal::default_host();
        let device = host.default_output_device().ok_or_else(|| Error::Unsupported("no audio device".into()))?;
        let def = device.default_output_config().map_err(|e| Error::Unsupported(format!("audio device: {e}")))?;
        let surround = channels > 2;
        // ALSA alone has its speakers in another order.
        let wide = Speakers::of(def.channels() as usize).count() as u16;
        let many = wide > 2 && host.id().name() != "ALSA";
        let wide = if surround && many { wide } else { 2 };
        let narrow = def.channels().clamp(1, 2);
        let fmt = def.sample_format();
        let attempt = |r: u32, channels: u16| -> Result<(cpal::Stream, Arc<Shared>)> {
            let config = cpal::StreamConfig { channels, sample_rate: r, buffer_size: cpal::BufferSize::Fixed(r / 20) };
            let shared = Arc::new(Shared::new(r, channels as usize));
            let (lost, on_lost) = (lost.clone(), on_lost.clone());
            let failed = move |e: cpal::Error| {
                log::warn!("audio stream: {e}");
                use cpal::ErrorKind::{DeviceNotAvailable, HostUnavailable, StreamInvalidated};
                if matches!(e.kind(), DeviceNotAvailable | HostUnavailable | StreamInvalidated)
                    && !lost.swap(true, Ordering::Relaxed)
                {
                    on_lost();
                }
            };
            let stream = match fmt {
                cpal::SampleFormat::I16 => build::<i16>(&device, &config, shared.clone(), failed),
                cpal::SampleFormat::U16 => build::<u16>(&device, &config, shared.clone(), failed),
                cpal::SampleFormat::I32 => build::<i32>(&device, &config, shared.clone(), failed),
                _ => build::<f32>(&device, &config, shared.clone(), failed),
            }?;
            Ok((stream, shared))
        };
        let try_rates = |channels: u16| {
            attempt(rate, channels).or_else(|e| {
                log::info!("audio: {rate} Hz not accepted ({e}), resampling to {} Hz", def.sample_rate());
                attempt(def.sample_rate(), channels)
            })
        };
        let (stream, shared) = if wide > 2 {
            try_rates(wide).or_else(|e| {
                log::warn!("audio: {wide} speakers not accepted ({e}), using two");
                try_rates(narrow)
            })?
        } else {
            try_rates(narrow)?
        };
        if surround {
            log::info!("audio: {channels} channels for {} speakers", shared.channels);
        }
        Ok(Self { stream, shared, running: std::cell::Cell::new(false), lost, surround: many.then_some(surround) })
    }

    /// Whether the device was opened for sound of this kind; if not, it plays it
    /// all the same, but may leave speakers silent.
    pub fn is_for(&self, channels: u16) -> bool {
        self.surround.is_none_or(|s| s == (channels > 2))
    }

    /// Whether the device is gone.
    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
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
        self.shared.shape().stretch.set_speed(speed);
    }

    pub fn set_volume(&self, v: f32) {
        self.shared.volume.store(v.clamp(0.0, MAX_VOLUME).to_bits(), Ordering::Relaxed);
    }

    /// Media time at which the sound queued so far ends.
    pub fn queued_until(&self) -> Option<Micros> {
        let ring = self.shared.ring();
        ring.time_of(ring.written, self.shared.frame_us())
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

/// A device nobody hears, which is asked for sound by hand: for tests.
#[doc(hidden)]
pub struct ManualDevice(Arc<Shared>);

impl ManualDevice {
    /// In stereo.
    pub fn new(rate: u32) -> Self {
        Self::with_speakers(rate, 2)
    }

    pub fn with_speakers(rate: u32, speakers: usize) -> Self {
        let shared = Shared::new(rate, speakers);
        shared.paused.store(false, Ordering::Relaxed);
        Self(Arc::new(shared))
    }

    pub fn sink(&self) -> AudioSink {
        AudioSink(self.0.clone())
    }

    /// Takes `frames` as a device does: the media time they start at, and how
    /// many of them are not silent.
    pub fn pull(&self, frames: usize) -> (Option<Micros>, usize) {
        let clock = || self.0.clock.lock().unwrap_or_else(|e| e.into_inner());
        *clock() = None;
        let mut out = vec![0.0f32; frames * self.0.channels];
        self.0.fill(&mut out, Duration::ZERO);
        let start = clock().map(|c| c.pos);
        (start, out.chunks(self.0.channels).filter(|f| f.iter().any(|s| *s != 0.0)).count())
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
    failed: impl FnMut(cpal::Error) + Send + 'static,
) -> Result<cpal::Stream> {
    device
        .build_output_stream::<T, _, _>(
            *config,
            move |out: &mut [T], info: &cpal::OutputCallbackInfo| {
                let ts = info.timestamp();
                let delay = ts.playback.checked_duration_since(ts.callback).unwrap_or_default();
                shared.fill(out, delay);
            },
            failed,
            None,
        )
        .map_err(|e| Error::Unsupported(format!("audio stream: {e}")))
}

/// `src`, with `sc` channels, for a device with `dc`.
fn map_channels(src: &[f32], sc: usize, dc: usize) -> Cow<'_, [f32]> {
    let frames = src.chunks_exact(sc);
    match (sc, dc) {
        (a, b) if a == b => src.into(),
        (1, _) => src.iter().flat_map(|&s| [s, s].into_iter().chain(std::iter::repeat_n(0.0, dc - 2))).collect(),
        (_, 1) => frames.map(|f| f.iter().sum::<f32>() / sc as f32).collect(),
        // Two for a device with more speakers: the others are silent.
        (2, _) => frames.flat_map(|f| f.iter().copied().chain(std::iter::repeat_n(0.0, dc - 2))).collect(),
        // Mixed for another device, which has just been replaced.
        _ => {
            let mut out = Vec::new();
            mix(&mut out, Speakers::of(sc).places(), Speakers::of(dc), src.len() / sc, |c, i| src[i * sc + c]);
            out.into()
        }
    }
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
    fn channels_for_every_device() {
        assert_eq!(*map_channels(&[0.5, -0.5], 1, 2), [0.5, 0.5, -0.5, -0.5]);
        assert_eq!(*map_channels(&[0.5, -0.5], 2, 1), [0.0]);
        assert_eq!(*map_channels(&[0.5], 1, 6), [0.5, 0.5, 0.0, 0.0, 0.0, 0.0]);
        assert_eq!(*map_channels(&[0.5, -0.5], 2, 4), [0.5, -0.5, 0.0, 0.0]);
        let six = [0.1, 0.2, 0.3, 0.4, 0.5, 0.6];
        assert_eq!(*map_channels(&six, 6, 8), [0.1, 0.2, 0.3, 0.4, 0.0, 0.0, 0.5, 0.6]);
        assert_eq!(map_channels(&six, 6, 2).len(), 2);
    }

    /// Six channels go through resampling and another speed like two.
    #[test]
    fn six_speakers_keep_the_time() {
        for (rate, speed) in [(48_000, 1.0), (44_100, 1.0), (48_000, 1.5)] {
            let dev = ManualDevice::with_speakers(48_000, 6);
            let sink = dev.sink();
            assert_eq!(sink.speakers(), Speakers::of(6));
            dev.0.speed.store(f32::to_bits(speed), Ordering::Relaxed);
            dev.0.shape().stretch.set_speed(speed as f64);
            let packet = vec![0.1f32; 1024 * 6];
            for i in 0..500i64 {
                let pts = i * 1024 * 1_000_000 / rate as i64;
                sink.push(&packet, 6, rate, pts);
                let queued = dev.0.ring().samples.len() / 6;
                if let (Some(at), _) = dev.pull(queued) {
                    assert!((-3_000..70_000).contains(&(pts - at)), "{rate} Hz, {speed}x, packet {i}: {} us", pts - at);
                }
            }
        }
    }

    /// Ten minutes of packets on a device with another rate, with times rounded
    /// as in MKV: the clock is right to the end.
    #[test]
    fn the_clock_does_not_drift() {
        let dev = ManualDevice::new(48_000);
        let sink = dev.sink();
        let packet = vec![0.1f32; 1024 * 2];
        let mut worst = 0;
        for i in 0..26_000i64 {
            let pts = (i * 1024 * 1000 / 44_100) * 1000;
            sink.push(&packet, 2, 44_100, pts);
            let queued = dev.0.ring().samples.len() / 2;
            let (at, _) = dev.pull(queued);
            // What came out before starts a little before this packet.
            if let Some(at) = at {
                worst = worst.max((at - pts).abs());
            }
        }
        assert!(worst < 3_000, "{worst} us off");
    }

    #[test]
    fn a_pause_in_the_file_is_silence() {
        let dev = ManualDevice::new(48_000);
        let sink = dev.sink();
        let packet = vec![0.1f32; 4800 * 2]; // 100 ms
        assert!(sink.bridge(0, 0));
        sink.push(&packet, 2, 48_000, 0);
        // The next sound comes 200 ms later than it could.
        assert!(sink.bridge(300_000, 0));
        sink.push(&packet, 2, 48_000, 300_000);
        assert_eq!(dev.pull(4800), (Some(0), 4800));
        assert_eq!(dev.pull(9600), (Some(100_000), 0));
        assert_eq!(dev.pull(4800), (Some(300_000), 4800));
        // A few milliseconds are not worth a click: the clock takes the step.
        assert!(sink.bridge(410_000, 0));
        sink.push(&packet, 2, 48_000, 410_000);
        assert_eq!(dev.pull(4800), (Some(410_000), 4800));
    }

    #[test]
    fn sound_that_starts_late_is_waited_for() {
        let dev = ManualDevice::new(48_000);
        let sink = dev.sink();
        // More silence than fits: the rest when there is room.
        assert!(!sink.bridge(700_000, 0));
        assert_eq!(dev.pull(24_000), (Some(0), 0));
        assert!(sink.bridge(700_000, 0));
        sink.push(&[0.1; 960], 2, 48_000, 700_000);
        assert_eq!(dev.pull(9600), (Some(500_000), 0));
        assert_eq!(dev.pull(480), (Some(700_000), 480));
    }

    #[test]
    fn time_that_passed_without_sound_counts() {
        let dev = ManualDevice::new(48_000);
        let sink = dev.sink();
        sink.push(&[0.1; 960], 2, 48_000, 0);
        dev.pull(480);
        // The player went on to 2.9 s before the file had sound again at 3 s.
        assert!(sink.bridge(3_000_000, 2_900_000));
        assert_eq!(dev.pull(4800), (Some(2_900_000), 0));
    }

    #[test]
    fn speed_keeps_the_times() {
        let dev = ManualDevice::new(48_000);
        let sink = dev.sink();
        dev.0.speed.store(2.0f32.to_bits(), Ordering::Relaxed);
        dev.0.shape().stretch.set_speed(2.0);
        let packet = vec![0.1f32; 1024 * 2];
        for i in 0..5_000i64 {
            sink.push(&packet, 2, 48_000, i * 1024 * 1000 / 48);
            let queued = dev.0.ring().samples.len() / 2;
            if let (Some(at), _) = dev.pull(queued) {
                let late = i * 1024 * 1000 / 48 - at;
                // At most what the search for a matching waveform holds back.
                assert!((-3_000..70_000).contains(&late), "packet {i}: {late} us");
            }
        }
    }

    #[test]
    fn packets_larger_than_the_buffer_are_taken() {
        let sink = ManualDevice::new(8_000).sink();
        assert!(sink.takes(65_535, 44_100));
        sink.push(&[0.1; 64], 2, 8_000, 0);
        assert!(!sink.takes(65_535, 44_100) && sink.takes(1000, 8_000));
    }

    #[test]
    fn clock_never_passes_buffered_audio() {
        let c = ClockSample { pos: 1_000_000, at: Instant::now() - Duration::from_secs(5), limit: 1_200_000, speed: 1.0 };
        assert_eq!(position_of(&c), 1_200_000);
    }
}
