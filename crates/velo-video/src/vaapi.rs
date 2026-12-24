//! GPU decoding through VA-API (cros-codecs: Rust bitstream parsers, the
//! GPU does the reconstruction).
//!
//! Pictures live in surfaces the VA driver allocates itself (desktop Mesa's
//! GBM cannot allocate NV12) and are copied out with `vaGetImage`, which the
//! GPU does; the renderer turns NV12 into RGB. (A zero-copy DMA-BUF path is
//! a later step.)

use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;

use cros_codecs::backend::vaapi::decoder::VaapiBackend;
use cros_codecs::decoder::stateless::h264::H264;
use cros_codecs::decoder::stateless::h265::H265;
use cros_codecs::decoder::stateless::vp8::Vp8;
use cros_codecs::decoder::stateless::vp9::Vp9;
use cros_codecs::decoder::stateless::{DecodeError, StatelessDecoder, StatelessVideoDecoder};
use cros_codecs::decoder::{DecodedHandle, DecoderEvent};
use cros_codecs::libva::{self, Display, Image, Surface, SurfacePool};
use cros_codecs::video_frame::{ReadMapping, VideoFrame as CrosFrame, WriteMapping};
use cros_codecs::{BlockingMode, DecodedFormat, Fourcc, Resolution};
use velo_core::{
    Codec, ColorSpace, DmaBuf, DmaBufPlane, Error, Extradata, Micros, Packet, PixelFormat, Result, StreamInfo,
    VideoDecoder, VideoFrame,
};

use crate::nal;

/// A decode target backed by a surface the VA driver allocates. It carries
/// no memory of its own; the surface is created when the decoder asks.
#[derive(Debug)]
pub struct VaFrame {
    resolution: Resolution,
    /// 10-bit 4:2:0 (P010) instead of NV12.
    ten_bit: bool,
    pool: Arc<SurfacePool>,
}

impl CrosFrame for VaFrame {
    type MemDescriptor = ();
    type NativeHandle = Surface<()>;

    fn fourcc(&self) -> Fourcc {
        Fourcc::from(if self.ten_bit { b"P010" } else { b"NV12" })
    }

    fn resolution(&self) -> Resolution {
        self.resolution.clone()
    }

    fn get_plane_size(&self) -> Vec<usize> {
        let b = if self.ten_bit { 2 } else { 1 };
        let (w, h) = (self.resolution.width as usize * b, self.resolution.height as usize);
        vec![w * h, w * h.div_ceil(2)]
    }

    fn get_plane_pitch(&self) -> Vec<usize> {
        let b = if self.ten_bit { 2 } else { 1 };
        vec![self.resolution.width as usize * b; 2]
    }

    fn map<'a>(&'a self) -> Result<Box<dyn ReadMapping<'a> + 'a>, String> {
        Err("VaFrame is read through vaGetImage".into())
    }

    fn map_mut<'a>(&'a mut self) -> Result<Box<dyn WriteMapping<'a> + 'a>, String> {
        Err("VaFrame is read through vaGetImage".into())
    }

    fn to_native_handle(&self, display: &Rc<Display>) -> Result<Self::NativeHandle, String> {
        display
            .pooled_surface(
                &self.pool,
                if self.ten_bit { libva::VA_RT_FORMAT_YUV420_10 } else { libva::VA_RT_FORMAT_YUV420 },
                if self.ten_bit { libva::VA_FOURCC_P010 } else { libva::VA_FOURCC_NV12 },
                self.resolution.width,
                self.resolution.height,
                libva::UsageHint::USAGE_HINT_DECODER,
            )
            .map_err(|e| format!("vaCreateSurfaces: {e}"))
    }
}

type Backend = VaapiBackend<VaFrame>;
type Handle = <StatelessDecoder<H264, Backend> as StatelessVideoDecoder>::Handle;
type Inner = Box<dyn StatelessVideoDecoder<Handle = Handle>>;

/// cros-codecs timestamps are unsigned; media times can be slightly negative.
const TS_BIAS: i64 = 1 << 40;

pub struct Vaapi {
    codec: Codec,
    display: Rc<Display>,
    pool: Arc<SurfacePool>,
    /// NV12 / P010 image formats of the driver, for `vaGetImage`.
    nv12: libva::VAImageFormat,
    p010: Option<libva::VAImageFormat>,
    dec: Inner,
    len_size: Option<usize>,
    param_sets: Vec<u8>,
    need_params: bool,
    wait_key: bool,
    buf: Vec<u8>,
    out: VecDeque<VideoFrame>,
    color: ColorSpace,
    name: &'static str,
    /// Always copy pictures to CPU memory.
    readable: bool,
    skip_before: Micros,
}

fn new_inner(codec: Codec, display: &Rc<Display>) -> Result<Inner> {
    let d = display.clone();
    let mode = BlockingMode::NonBlocking;
    let e = |e: cros_codecs::decoder::stateless::NewStatelessDecoderError| Error::Unsupported(format!("vaapi: {e}"));
    Ok(match codec {
        Codec::H264 => Box::new(StatelessDecoder::<H264, Backend>::new_vaapi(d, mode).map_err(e)?),
        Codec::Hevc => Box::new(StatelessDecoder::<H265, Backend>::new_vaapi(d, mode).map_err(e)?),
        Codec::Vp9 => Box::new(StatelessDecoder::<Vp9, Backend>::new_vaapi(d, mode).map_err(e)?),
        Codec::Vp8 => Box::new(StatelessDecoder::<Vp8, Backend>::new_vaapi(d, mode).map_err(e)?),
        c => return Err(Error::Unsupported(format!("vaapi: {c}"))),
    })
}

/// Parameter sets and NAL length size from an `hvcC` record.
fn parse_hvcc(rec: &[u8]) -> Result<(usize, Vec<u8>)> {
    let bad = || Error::Malformed("hvcC record".into());
    if rec.len() < 23 {
        return Err(bad());
    }
    let len_size = (rec[21] & 3) as usize + 1;
    let mut out = Vec::new();
    let mut i = 23;
    for _ in 0..rec[22] {
        i += 1; // array type
        let n = u16::from_be_bytes([*rec.get(i).ok_or_else(bad)?, *rec.get(i + 1).ok_or_else(bad)?]) as usize;
        i += 2;
        for _ in 0..n {
            let len = u16::from_be_bytes([*rec.get(i).ok_or_else(bad)?, *rec.get(i + 1).ok_or_else(bad)?]) as usize;
            i += 2;
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(rec.get(i..i + len).ok_or_else(bad)?);
            i += len;
        }
    }
    Ok((len_size, out))
}

impl Vaapi {
    pub fn new(stream: &StreamInfo) -> Result<Self> {
        let display = Display::open().ok_or_else(|| Error::Unsupported("no VA-API display".into()))?;
        let formats =
            display.query_image_formats().map_err(|e| Error::Unsupported(format!("vaQueryImageFormats: {e}")))?;
        let nv12 = formats
            .iter()
            .find(|f| f.fourcc == libva::VA_FOURCC_NV12)
            .copied()
            .ok_or_else(|| Error::Unsupported("driver has no NV12 images".into()))?;
        let p010 = formats.iter().find(|f| f.fourcc == libva::VA_FOURCC_P010).copied();
        let dec = new_inner(stream.codec, &display)?;
        let (len_size, param_sets) = match &stream.extradata {
            Extradata::Avcc(r) => {
                let (n, ps) = nal::parse_avcc(r)?;
                (Some(n), ps)
            }
            Extradata::Hvcc(r) => {
                let (n, ps) = parse_hvcc(r)?;
                (Some(n), ps)
            }
            _ => (None, Vec::new()),
        };
        let name = match stream.codec {
            Codec::H264 => "h264/vaapi",
            Codec::Hevc => "hevc/vaapi",
            Codec::Vp9 => "vp9/vaapi",
            Codec::Vp8 => "vp8/vaapi",
            _ => "vaapi",
        };
        Ok(Self {
            codec: stream.codec,
            display,
            pool: Arc::default(),
            nv12,
            p010,
            dec,
            len_size,
            param_sets,
            need_params: true,
            wait_key: true,
            buf: Vec::with_capacity(1 << 16),
            out: VecDeque::new(),
            color: if stream.height >= 720 { ColorSpace::Bt709 } else { ColorSpace::Bt601 },
            name,
            readable: false,
            skip_before: Micros::MIN,
        })
    }

    /// Hands out pictures in CPU memory whatever `ZERO_COPY` says.
    pub fn readable(mut self) -> Self {
        self.readable = true;
        self
    }

    /// Copies decoded pictures out of the GPU buffers.
    /// Hands the surface to the renderer as DMA-BUFs: no pixels are copied.
    fn export(&self, surface: &Surface<()>, pts: i64, w: u32, h: u32, ten_bit: bool) -> Result<VideoFrame> {
        let d = surface
            .export_prime_layers(false)
            .map_err(|e| Error::Decode(format!("vaExportSurfaceHandle: {e}")))?;
        if d.layers.len() < 2 {
            return Err(Error::Decode(format!("expected 2 layers, got {}", d.layers.len())));
        }
        let mut planes = Vec::with_capacity(2);
        for l in d.layers.iter().take(2) {
            let o = &d.objects[l.object_index[0] as usize];
            planes.push(DmaBufPlane {
                fd: o.fd.try_clone().map_err(|e| Error::Decode(format!("dup: {e}")))?,
                offset: l.offset[0] as u64,
                pitch: l.pitch[0] as u64,
                modifier: o.drm_format_modifier,
            });
        }
        Ok(VideoFrame {
            pts,
            width: w,
            height: h,
            format: if ten_bit { PixelFormat::P010 } else { PixelFormat::Nv12 },
            color: self.color,
            full_range: false,
            strides: [0; 3],
            planes: [Vec::new(), Vec::new(), Vec::new()],
            gpu: Some(Arc::new(DmaBuf { planes, lease: surface.lease() })),
        })
    }

    /// Copies the picture to CPU memory with vaGetImage.
    fn read_back(
        &self,
        surface: &Surface<()>,
        pts: i64,
        coded: (u32, u32),
        res: (u32, u32),
        ten_bit: bool,
    ) -> Result<VideoFrame> {
        let format = if ten_bit {
            self.p010.ok_or_else(|| Error::Unsupported("driver has no P010 images".into()))?
        } else {
            self.nv12
        };
        let bps = if ten_bit { 2 } else { 1 };
        let image = Image::create_from(surface, format, coded, res)
            .map_err(|e| Error::Decode(format!("vaGetImage: {e}")))?;
        let va = *image.image();
        let data: &[u8] = image.as_ref();
        let (w, hgt) = (res.0 as usize, res.1 as usize);
        let copy = |offset: usize, pitch: usize, rows: usize, row_bytes: usize| {
            let mut v = Vec::with_capacity(rows * row_bytes);
            for r in 0..rows {
                let at = offset + r * pitch;
                v.extend_from_slice(&data[at..at + row_bytes]);
            }
            v
        };
        let uv_bytes = w.div_ceil(2) * 2 * bps;
        let y = copy(va.offsets[0] as usize, va.pitches[0] as usize, hgt, w * bps);
        let uv = copy(va.offsets[1] as usize, va.pitches[1] as usize, hgt.div_ceil(2), uv_bytes);
        Ok(VideoFrame {
            pts,
            width: res.0,
            height: res.1,
            format: if ten_bit { PixelFormat::P010 } else { PixelFormat::Nv12 },
            color: self.color,
            full_range: false,
            strides: [w * bps, uv_bytes, 0],
            planes: [y, uv, Vec::new()],
            gpu: None,
        })
    }

    fn collect(&mut self) -> Result<()> {
        while let Some(ev) = self.dec.next_event() {
            match ev {
                DecoderEvent::FrameReady(h) => {
                    if (h.timestamp() as i64 - TS_BIAS) < self.skip_before {
                        continue;
                    }
                    h.sync().map_err(|e| Error::Decode(format!("vaapi sync: {e}")))?;
                    let res = h.display_resolution();
                    let coded = h.coded_resolution();
                    let pts = h.timestamp() as i64 - TS_BIAS;
                    let ten_bit = self.dec.stream_info().is_some_and(|i| i.format == DecodedFormat::I010);
                    let handle = h.borrow();
                    let frame = if !self.readable && velo_core::ZERO_COPY.load(std::sync::atomic::Ordering::Relaxed) {
                        self.export(handle.surface(), pts, res.width, res.height, ten_bit)?
                    } else {
                        let size = ((coded.width, coded.height), (res.width, res.height));
                        self.read_back(handle.surface(), pts, size.0, size.1, ten_bit)?
                    };
                    drop(handle);
                    self.out.push_back(frame);
                }
                DecoderEvent::FormatChanged => {
                    if let Some(info) = self.dec.stream_info()
                        && !matches!(info.format, DecodedFormat::NV12 | DecodedFormat::I010)
                    {
                        return Err(Error::Unsupported(format!("vaapi output {:?}", info.format)));
                    }
                }
            }
        }
        Ok(())
    }

    fn decode_au(&mut self, ts: u64) -> Result<()> {
        let mut offset = 0;
        let mut stalls = 0;
        while offset < self.buf.len() {
            // Zero bytes may pad a NAL unit (`trailing_zero_8bits`, common in
            // `avcC` parameter sets). cros-codecs skips them to find the next
            // start code but does not count them as consumed, so skip them
            // here or every later offset falls short.
            while self.buf[offset..].starts_with(&[0, 0, 0, 0]) {
                offset += 1;
            }
            let info = self.dec.stream_info().map(|i| (i.coded_resolution.clone(), i.format == DecodedFormat::I010));
            let pool = &self.pool;
            let mut alloc =
                || info.clone().map(|(resolution, ten_bit)| VaFrame { resolution, ten_bit, pool: pool.clone() });
            match self.dec.decode(ts, &self.buf[offset..], &mut alloc) {
                Ok(n) => {
                    offset += n;
                    stalls = 0;
                    // Some encoders pad NAL units with zero bytes, which the
                    // parser leaves behind as trailing_zero_8bits: nothing left.
                    if self.buf[offset.min(self.buf.len())..].iter().all(|&b| b == 0) {
                        break;
                    }
                }
                Err(DecodeError::CheckEvents) | Err(DecodeError::NotEnoughOutputBuffers(_)) => {
                    self.collect()?;
                    stalls += 1;
                    if stalls > 64 {
                        return Err(Error::Decode("vaapi: decoder made no progress".into()));
                    }
                }
                Err(e) => return Err(Error::Decode(format!("vaapi: {e}"))),
            }
        }
        self.collect()
    }
}

impl VideoDecoder for Vaapi {
    fn name(&self) -> &'static str {
        self.name
    }

    fn send(&mut self, p: &Packet) -> Result<()> {
        if self.wait_key {
            if !p.keyframe {
                return Ok(());
            }
            self.wait_key = false;
        }
        self.buf.clear();
        if self.need_params {
            self.buf.extend_from_slice(&self.param_sets);
            self.need_params = false;
        }
        match self.len_size {
            Some(n) => nal::to_annex_b(&p.data, n, &mut self.buf)?,
            None => self.buf.extend_from_slice(&p.data),
        }
        let ts = (p.pts + TS_BIAS).max(0) as u64;
        if let Err(e) = self.decode_au(ts) {
            self.reset();
            return Err(e);
        }
        Ok(())
    }

    fn disposable(&self, p: &Packet) -> bool {
        matches!(self.codec, Codec::H264 | Codec::Hevc) && crate::nal::disposable(&p.data, self.len_size, self.codec == Codec::Hevc)
    }

    fn skip_before(&mut self, t: Micros) {
        self.skip_before = t;
    }

    fn receive(&mut self) -> Option<VideoFrame> {
        self.out.pop_front()
    }

    fn drain(&mut self) {
        if let Err(e) = self.dec.flush() {
            log::warn!("vaapi flush: {e}");
        }
        if let Err(e) = self.collect() {
            log::warn!("{e}");
        }
    }

    fn reset(&mut self) {
        match new_inner(self.codec, &self.display) {
            Ok(d) => self.dec = d,
            Err(e) => log::error!("{e}"),
        }
        self.out.clear();
        self.need_params = true;
        self.wait_key = true;
    }
}

/// Whether VA-API can open a decoder for this stream on this machine.
pub fn probe(stream: &StreamInfo) -> bool {
    matches!(stream.codec, Codec::H264 | Codec::Hevc | Codec::Vp9 | Codec::Vp8)
        && Display::open().is_some_and(|d| new_inner(stream.codec, &d).is_ok())
}
