//! GPU decoding through VA-API (cros-codecs: Rust bitstream parsers, the
//! GPU does the reconstruction).
//!
//! Pictures live in surfaces the VA driver allocates itself (desktop Mesa's
//! GBM cannot allocate NV12). The renderer gets them as DMA-BUFs, without a
//! copy, or else through `vaGetImage`.

use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;

use cros_codecs::backend::vaapi::decoder::VaapiBackend;
use cros_codecs::decoder::stateless::av1::Av1;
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
    Codec, Codes, Color, DmaBuf, DmaBufPlane, Error, Extradata, Micros, Packet, PixelFormat, Result, StreamInfo,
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
        self.resolution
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
    /// The time of the packet that is being decoded.
    now: Micros,
    color: Color,
    /// What the container says about the colours, for a picture this high.
    codes: Codes,
    height: u32,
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
        Codec::Av1 => {
            // Not even the driver would say so before the first picture.
            let known = display.query_config_profiles().unwrap_or_default();
            if !known.contains(&libva::VAProfile::VAProfileAV1Profile0) {
                return Err(Error::Unsupported("the graphics card does not know AV1".into()));
            }
            Box::new(StatelessDecoder::<Av1, Backend>::new_vaapi(d, mode).map_err(e)?)
        }
        c => return Err(Error::Unsupported(format!("vaapi: {c}"))),
    })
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
                let (n, ps) = nal::parse_hvcc(r)?;
                (Some(n), ps)
            }
            // Four bytes, and what the stream begins with.
            Extradata::Av1c(r) => (None, r.get(4..).unwrap_or_default().to_vec()),
            _ => (None, Vec::new()),
        };
        let mut stream = stream.clone();
        if let Some(sequence) = crate::av1::sequence(&param_sets).filter(|_| stream.codec == Codec::Av1) {
            if !sequence.usual {
                return Err(Error::Unsupported("vaapi: AV1 that is not 4:2:0 with 8 or 10 bits".into()));
            }
            stream.codes = sequence.codes.or(stream.codes);
        }
        let name = match stream.codec {
            Codec::H264 => "h264/vaapi",
            Codec::Hevc => "hevc/vaapi",
            Codec::Vp9 => "vp9/vaapi",
            Codec::Vp8 => "vp8/vaapi",
            Codec::Av1 => "av1/vaapi",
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
            now: 0,
            color: stream.color(),
            codes: stream.codes,
            height: stream.height,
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
            strides: [0; 3],
            planes: [Vec::new(), Vec::new(), Vec::new()],
            interlaced: false,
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
            strides: [w * bps, uv_bytes, 0],
            planes: [y, uv, Vec::new()],
            interlaced: false,
            gpu: None,
        })
    }

    fn collect(&mut self) -> Result<()> {
        while let Some(ev) = self.dec.next_event() {
            match ev {
                DecoderEvent::FrameReady(h) => {
                    // VP9 and AV1 may show a picture that was decoded long before,
                    // with the time it had then. They show nothing late.
                    let pts = match self.codec {
                        Codec::Vp9 | Codec::Av1 => self.now,
                        _ => h.timestamp() as i64 - TS_BIAS,
                    };
                    if pts < self.skip_before {
                        continue;
                    }
                    h.sync().map_err(|e| Error::Decode(format!("vaapi sync: {e}")))?;
                    let res = h.display_resolution();
                    let coded = h.coded_resolution();
                    let ten_bit = self.dec.stream_info().is_some_and(|i| i.format == DecodedFormat::I010);
                    let handle = h.borrow();
                    let frame = if !self.readable && velo_core::ZERO_COPY.load(std::sync::atomic::Ordering::Relaxed) {
                        self.export(handle.shown_surface(), pts, res.width, res.height, ten_bit)?
                    } else {
                        let size = ((coded.width, coded.height), (res.width, res.height));
                        self.read_back(handle.shown_surface(), pts, size.0, size.1, ten_bit)?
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
            let has_codes = matches!(self.codec, Codec::H264 | Codec::Hevc);
            while has_codes && self.buf[offset..].starts_with(&[0, 0, 0, 0]) {
                offset += 1;
            }
            let info = self.dec.stream_info().map(|i| (i.coded_resolution, i.format == DecodedFormat::I010));
            let pool = &self.pool;
            let mut alloc =
                || info.map(|(resolution, ten_bit)| VaFrame { resolution, ten_bit, pool: pool.clone() });
            match self.dec.decode(ts, &self.buf[offset..], &mut alloc) {
                Ok(n) => {
                    offset += n;
                    stalls = 0;
                    // Some encoders pad NAL units with zero bytes, which the
                    // parser leaves behind as trailing_zero_8bits: nothing left.
                    if has_codes && self.buf[offset.min(self.buf.len())..].iter().all(|&b| b == 0) {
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
        let said = match self.codec {
            Codec::Vp9 if p.keyframe => crate::vp9::colours(&p.data),
            Codec::Av1 if p.keyframe => crate::av1::sequence(&p.data).map(|s| s.codes),
            _ => None,
        };
        if let Some(codes) = said {
            self.color = codes.or(self.codes).resolve(self.height);
        }
        self.now = p.pts;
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
        // Damaged data may be more than the parser is ready for. That costs the
        // pictures up to the next keyframe, as any other error, not the film.
        let run = std::panic::AssertUnwindSafe(|| self.decode_au(ts));
        let crashed = |_| Err(Error::Decode("vaapi: the decoder crashed on this packet".into()));
        let result = std::panic::catch_unwind(run).unwrap_or_else(crashed);
        if result.is_err() {
            self.reset();
        }
        result
    }

    fn disposable(&self, p: &Packet) -> bool {
        match self.codec {
            Codec::H264 | Codec::Hevc => nal::disposable(&p.data, self.len_size, self.codec == Codec::Hevc),
            Codec::Vp9 => crate::vp9::disposable(&p.data),
            _ => false,
        }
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
    matches!(stream.codec, Codec::H264 | Codec::Hevc | Codec::Vp9 | Codec::Vp8 | Codec::Av1)
        && Display::open().is_some_and(|d| new_inner(stream.codec, &d).is_ok())
}
