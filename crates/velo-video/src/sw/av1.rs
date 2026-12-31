//! AV1 on the CPU with rav1d (the Rust port of dav1d), multi-threaded.

use std::ptr::NonNull;

use velo_core::{Codes, Error, Extradata, Packet, PixelFormat, Result, StreamInfo, VideoDecoder, VideoFrame};
use rav1d::Dav1dResult;
use rav1d::include::dav1d::data::Dav1dData;
use rav1d::include::dav1d::dav1d::{Dav1dContext, Dav1dSettings};
use rav1d::include::dav1d::headers::{DAV1D_PIXEL_LAYOUT_I400, DAV1D_PIXEL_LAYOUT_I422, DAV1D_PIXEL_LAYOUT_I444};
use rav1d::include::dav1d::picture::Dav1dPicture;
use rav1d::src::lib::{
    dav1d_close, dav1d_data_create, dav1d_data_unref, dav1d_default_settings, dav1d_flush, dav1d_get_picture,
    dav1d_open, dav1d_picture_unref, dav1d_send_data,
};

const EAGAIN: i32 = -11;

pub struct Av1Cpu {
    ctx: Option<Dav1dContext>,
    /// Sequence header OBUs from av1C, fed before the first packet.
    config: Vec<u8>,
    need_config: bool,
    wait_key: bool,
    out: std::collections::VecDeque<VideoFrame>,
    /// What the container says about the colours.
    codes: Codes,
}

// SAFETY: the context is only used through `&mut self`; rav1d's own worker
// threads synchronise internally.
unsafe impl Send for Av1Cpu {}

fn ok(r: Dav1dResult) -> std::result::Result<(), i32> {
    if r.0 >= 0 { Ok(()) } else { Err(r.0) }
}

impl Av1Cpu {
    pub fn new(stream: &StreamInfo) -> Result<Self> {
        let mut s = std::mem::MaybeUninit::<Dav1dSettings>::zeroed();
        // SAFETY: dav1d_default_settings fills every field.
        let mut s = unsafe {
            dav1d_default_settings(NonNull::new(s.as_mut_ptr()).expect("not null"));
            s.assume_init()
        };
        // One thread per physical core is as fast as one per logical core here
        // and burns less CPU; small machines use everything they have.
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        s.n_threads = (cores / 2).clamp(cores.min(4), 8) as i32;
        // Pictures decoded in parallel cost memory, so only sizes above 1080p,
        // which need the speed, get more of them.
        s.max_frame_delay = if stream.width as u64 * stream.height as u64 > 1920 * 1088 { 4 } else { 2 };
        let mut ctx: Option<Dav1dContext> = None;
        // SAFETY: both pointers are valid for the call.
        ok(unsafe { dav1d_open(Some(NonNull::from(&mut ctx)), Some(NonNull::from(&mut s))) })
            .map_err(|e| Error::Decode(format!("dav1d_open: {e}")))?;
        // av1C: 4 header bytes, then configOBUs (usually the sequence header).
        let config = match &stream.extradata {
            Extradata::Av1c(r) if r.len() > 4 => r[4..].to_vec(),
            _ => Vec::new(),
        };
        Ok(Self {
            ctx,
            need_config: !config.is_empty(),
            config,
            wait_key: true,
            out: Default::default(),
            codes: stream.codes,
        })
    }

    /// Feeds one buffer, taking a picture out after every step.
    fn feed(&mut self, bytes: &[u8], pts: i64) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let mut data = Dav1dData::default();
        // SAFETY: dav1d_data_create allocates `len` bytes owned by `data`.
        let dst = unsafe { dav1d_data_create(Some(NonNull::from(&mut data)), bytes.len()) };
        if dst.is_null() {
            return Err(Error::Decode("dav1d: out of memory".into()));
        }
        // SAFETY: `dst` points at `bytes.len()` writable bytes.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len()) };
        data.m.timestamp = pts;
        let mut result = Ok(());
        // A damaged file must not keep it here for ever.
        for _ in 0..1000 {
            // SAFETY: ctx is open; data is valid.
            result = match ok(unsafe { dav1d_send_data(self.ctx, Some(NonNull::from(&mut data))) }) {
                // Full: it takes the rest once a picture is out.
                Ok(()) | Err(EAGAIN) => self.take().map(drop),
                Err(e) => Err(Error::Decode(format!("dav1d_send_data: {e}"))),
            };
            if data.sz == 0 || result.is_err() {
                break;
            }
        }
        // SAFETY: releases what is left of the buffer created above.
        unsafe { dav1d_data_unref(Some(NonNull::from(&mut data))) };
        result
    }

    /// Takes out the next picture; `false` if none is ready. Asking twice in a
    /// row makes the decoder finish all it is working on, which leaves its
    /// threads without work: only the end of the video is worth that.
    fn take(&mut self) -> Result<bool> {
        let mut pic = Dav1dPicture::default();
        // SAFETY: ctx is open; pic is a valid out-pointer.
        match ok(unsafe { dav1d_get_picture(self.ctx, Some(NonNull::from(&mut pic))) }) {
            Ok(()) => {
                self.out.extend(self.convert(&pic));
                // SAFETY: pic was filled by dav1d_get_picture.
                unsafe { dav1d_picture_unref(Some(NonNull::from(&mut pic))) };
                Ok(true)
            }
            Err(EAGAIN) => Ok(false),
            Err(e) => Err(Error::Decode(format!("dav1d_get_picture: {e}"))),
        }
    }

    fn convert(&self, pic: &Dav1dPicture) -> Option<VideoFrame> {
        let (w, h) = (pic.p.w as usize, pic.p.h as usize);
        let hbd = pic.p.bpc > 8;
        let bps = if hbd { 2 } else { 1 };
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let mut planes: [Vec<u8>; 3] = Default::default();
        for (i, plane) in planes.iter_mut().enumerate() {
            let (pw, ph) = if i == 0 { (w, h) } else { (cw, ch) };
            if i > 0 && pic.p.layout == DAV1D_PIXEL_LAYOUT_I400 {
                *plane = if hbd { 512u16.to_le_bytes().repeat(pw * ph) } else { vec![128; pw * ph] };
                continue;
            }
            // How large the plane is in the file. The rest of the player knows
            // colours at half the size, so finer ones are averaged.
            let (sw, sh) = match pic.p.layout {
                DAV1D_PIXEL_LAYOUT_I444 => (w, h),
                DAV1D_PIXEL_LAYOUT_I422 if i > 0 => (pw, h),
                _ => (pw, ph),
            };
            let ptr = pic.data[i]?.as_ptr() as *const u8;
            let stride = pic.stride[(i > 0) as usize];
            // SAFETY: rav1d guarantees `sh` rows, `stride` bytes apart, with
            // `sw` samples each. The picture outlives the closure.
            let row = |y: usize| unsafe { std::slice::from_raw_parts(ptr.offset(y as isize * stride), sw * bps) };
            plane.reserve_exact(pw * bps * ph);
            if (sw, sh) == (pw, ph) && pic.p.bpc <= 10 {
                (0..ph).for_each(|y| plane.extend_from_slice(row(y)));
                continue;
            }
            shrink(plane, row, (sw, sh), (pw, ph), pic.p.bpc as u32);
        }
        // SAFETY: the picture keeps its header alive.
        let said = pic.seq_hdr.map(|h| unsafe { h.as_ref() }).map(|h| Codes {
            primaries: h.pri as u8,
            transfer: h.trc as u8,
            matrix: h.mtrx as u8,
            full_range: Some(h.color_range != 0),
        });
        Some(VideoFrame {
            pts: pic.m.timestamp,
            width: w as u32,
            height: h as u32,
            format: if hbd { PixelFormat::I420P10 } else { PixelFormat::I420 },
            color: said.unwrap_or_default().or(self.codes).resolve(h as u32),
            strides: [w * bps, cw * bps, cw * bps],
            planes,
            interlaced: false,
            gpu: None,
        })
    }
}

/// Writes a plane of `from` samples as one of `to`, with ten bits instead of
/// twelve.
fn shrink<'a>(
    out: &mut Vec<u8>,
    row: impl Fn(usize) -> &'a [u8],
    from: (usize, usize),
    to: (usize, usize),
    bits: u32,
) {
    let read = |row: &[u8], x: usize| match bits {
        8 => row[x] as u32,
        _ => u16::from_le_bytes([row[2 * x], row[2 * x + 1]]) as u32,
    };
    // With an odd size the last sample stands for itself.
    let (dx, dy) = ((from.0 > to.0) as usize, (from.1 > to.1) as usize);
    let shift = 2 + bits.saturating_sub(10);
    for y in 0..to.1 {
        let (y0, y1) = (y << dy, ((y << dy) + dy).min(from.1 - 1));
        let (a, b) = (row(y0), row(y1));
        for x in 0..to.0 {
            let (x0, x1) = (x << dx, ((x << dx) + dx).min(from.0 - 1));
            let sum = read(a, x0) + read(a, x1) + read(b, x0) + read(b, x1);
            let mean = (sum + (1 << (shift - 1))) >> shift;
            match bits {
                8 => out.push(mean as u8),
                _ => out.extend_from_slice(&(mean.min(1023) as u16).to_le_bytes()),
            }
        }
    }
}

impl Drop for Av1Cpu {
    fn drop(&mut self) {
        // SAFETY: closes the context opened in `new`.
        unsafe { dav1d_close(Some(NonNull::from(&mut self.ctx))) };
    }
}

impl VideoDecoder for Av1Cpu {
    fn name(&self) -> &'static str {
        "av1/rav1d"
    }

    fn send(&mut self, p: &Packet) -> Result<()> {
        if self.wait_key {
            if !p.keyframe {
                return Ok(());
            }
            self.wait_key = false;
        }
        if self.need_config {
            self.need_config = false;
            let config = std::mem::take(&mut self.config);
            let r = self.feed(&config, p.pts);
            self.config = config;
            r?;
        }
        if let Err(e) = self.feed(&p.data, p.pts) {
            self.reset();
            return Err(e);
        }
        Ok(())
    }

    fn receive(&mut self) -> Option<VideoFrame> {
        self.out.pop_front()
    }

    fn drain(&mut self) {
        // Pictures after a damaged one are still good.
        let mut damaged = 0;
        while damaged < 8 {
            match self.take() {
                Ok(true) => {}
                Ok(false) => break,
                Err(_) => damaged += 1,
            }
        }
    }

    fn reset(&mut self) {
        // SAFETY: ctx is open.
        unsafe { dav1d_flush(self.ctx.expect("open")) };
        self.out.clear();
        self.wait_key = true;
        self.need_config = !self.config.is_empty();
    }
}
