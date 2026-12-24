//! GPU decoding on Windows through Media Foundation, the decoders that come
//! with the system (H.264) or from the Microsoft Store (HEVC, VP9, AV1).
//!
//! They work on the graphics card when they are given a Direct3D device, and
//! on the CPU otherwise. Pictures are copied to CPU memory either way.

use std::collections::VecDeque;
use std::mem::ManuallyDrop;

use velo_core::{
    Codec, ColorSpace, Error, Extradata, Micros, Packet, PixelFormat, Result, StreamInfo, VideoDecoder, VideoFrame,
};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device, ID3D11Multithread,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
use windows::core::{GUID, Interface};

use crate::nal;

/// Media times can be slightly negative, which decoders do not expect.
const BIAS: Micros = 1 << 40;

pub struct MediaFoundation {
    codec: Codec,
    name: &'static str,
    transform: IMFTransform,
    /// Lends the graphics card to the decoder; has to outlive it.
    _device: Option<IMFDXGIDeviceManager>,
    /// The decoder brings its own pictures (those on the graphics card).
    own_samples: bool,
    layout: Option<Layout>,
    len_size: Option<usize>,
    param_sets: Vec<u8>,
    need_params: bool,
    wait_key: bool,
    buf: Vec<u8>,
    out: VecDeque<VideoFrame>,
    color: ColorSpace,
    skip_before: Micros,
}

/// How the decoder lays out its pictures.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Layout {
    ten_bit: bool,
    /// Size in memory, in whole blocks.
    coded: (u32, u32),
    /// The part to show.
    left: u32,
    top: u32,
    width: u32,
    height: u32,
}

fn decode_error(what: &str) -> impl Fn(windows::core::Error) -> Error + '_ {
    move |e| Error::Decode(format!("{what}: {e}"))
}

fn unsupported(what: &str) -> impl Fn(windows::core::Error) -> Error + '_ {
    move |e| Error::Unsupported(format!("{what}: {e}"))
}

/// The format, and the names of its decoder with and without the graphics card.
fn subtype(codec: Codec) -> Option<(GUID, [&'static str; 2])> {
    Some(match codec {
        Codec::H264 => (MFVideoFormat_H264, ["h264/d3d11", "h264/mf"]),
        Codec::Hevc => (MFVideoFormat_HEVC, ["hevc/d3d11", "hevc/mf"]),
        Codec::Vp8 => (MFVideoFormat_VP80, ["vp8/d3d11", "vp8/mf"]),
        Codec::Vp9 => (MFVideoFormat_VP90, ["vp9/d3d11", "vp9/mf"]),
        Codec::Av1 => (MFVideoFormat_AV1, ["av1/d3d11", "av1/mf"]),
        _ => return None,
    })
}

/// COM for this thread and Media Foundation for the process, both once.
fn start() -> Result<()> {
    use std::sync::OnceLock;
    static STARTED: OnceLock<Option<windows::core::Error>> = OnceLock::new();
    // SAFETY: plain start-up calls. A thread that already runs COM in another
    // way is fine too, so that error does not matter.
    let failed = unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        STARTED.get_or_init(|| MFStartup(MF_VERSION, MFSTARTUP_LITE).err())
    };
    match failed {
        None => Ok(()),
        Some(e) => Err(Error::Unsupported(format!("Media Foundation: {e}"))),
    }
}

/// The best decoder installed for `format`.
fn find(format: GUID) -> Result<IMFTransform> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: format };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut n = 0;
    // SAFETY: `list` holds `n` entries, each dropped once by taking it out,
    // and the array itself is freed as documented.
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_DECODER,
            MFT_ENUM_FLAG(MFT_ENUM_FLAG_SYNCMFT.0 | MFT_ENUM_FLAG_LOCALMFT.0 | MFT_ENUM_FLAG_SORTANDFILTER.0),
            Some(&input),
            None,
            &mut list,
            &mut n,
        )
        .map_err(unsupported("decoder list"))?;
        let found: Vec<IMFActivate> = (0..n as usize).filter_map(|i| list.add(i).read()).collect();
        CoTaskMemFree(Some(list.cast()));
        found
            .iter()
            .find_map(|a| a.ActivateObject::<IMFTransform>().ok())
            .ok_or_else(|| Error::Unsupported("Windows has no decoder for this video".into()))
    }
}

/// A graphics card that decodes video, for the decoder to use.
fn device() -> windows::core::Result<IMFDXGIDeviceManager> {
    // SAFETY: the out-pointers are valid for the calls; every object is
    // reference counted.
    unsafe {
        let mut dev: Option<ID3D11Device> = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            None,
        )?;
        let dev = dev.ok_or_else(windows::core::Error::empty)?;
        // The decoder has threads of its own.
        let _ = dev.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
        let (mut token, mut manager) = (0, None);
        MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
        let manager = manager.ok_or_else(windows::core::Error::empty)?;
        manager.ResetDevice(&dev, token)?;
        Ok(manager)
    }
}

/// Offers the graphics card; `None` when the decoder or the computer has no
/// use for it.
fn lend_device(t: &IMFTransform) -> Option<IMFDXGIDeviceManager> {
    // SAFETY: the manager is kept alive next to the decoder.
    unsafe {
        if t.GetAttributes().ok()?.GetUINT32(&MF_SA_D3D11_AWARE).ok()? == 0 {
            return None;
        }
        let manager = device().inspect_err(|e| log::info!("Direct3D video: {e}")).ok()?;
        t.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize).ok()?;
        Some(manager)
    }
}

/// A number pair as Media Foundation packs it.
fn pack(high: u32, low: u32) -> u64 {
    (high as u64) << 32 | low as u64
}

impl MediaFoundation {
    pub fn new(stream: &StreamInfo) -> Result<Self> {
        let (format, names) =
            subtype(stream.codec).ok_or_else(|| Error::Unsupported(format!("Media Foundation: {}", stream.codec)))?;
        start()?;
        let (len_size, param_sets) = match &stream.extradata {
            Extradata::Avcc(r) => {
                let (n, ps) = nal::parse_avcc(r)?;
                (Some(n), ps)
            }
            Extradata::Hvcc(r) => {
                let (n, ps) = nal::parse_hvcc(r)?;
                (Some(n), ps)
            }
            _ => (None, Vec::new()),
        };
        let transform = find(format)?;
        let device = lend_device(&transform);
        // SAFETY: the media type is filled in before it is handed over.
        unsafe {
            let e = unsupported("decoder input");
            let input = MFCreateMediaType().map_err(&e)?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(&e)?;
            input.SetGUID(&MF_MT_SUBTYPE, &format).map_err(&e)?;
            input.SetUINT64(&MF_MT_FRAME_SIZE, pack(stream.width, stream.height)).map_err(&e)?;
            input
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_MixedInterlaceOrProgressive.0 as u32)
                .map_err(&e)?;
            transform.SetInputType(0, &input, 0).map_err(&e)?;
        }
        let mut s = Self {
            codec: stream.codec,
            name: names[usize::from(device.is_none())],
            transform,
            _device: device,
            own_samples: false,
            layout: None,
            len_size,
            param_sets,
            need_params: true,
            wait_key: true,
            buf: Vec::with_capacity(1 << 16),
            out: VecDeque::new(),
            color: if stream.height >= 720 { ColorSpace::Bt709 } else { ColorSpace::Bt601 },
            skip_before: Micros::MIN,
        };
        s.choose_output()?;
        // SAFETY: messages without arguments.
        unsafe {
            let e = unsupported("decoder start");
            s.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).map_err(&e)?;
            s.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0).map_err(&e)?;
        }
        Ok(s)
    }

    /// Asks for pictures the renderer can show. Called again when the video
    /// turns out to differ from what the container said.
    fn choose_output(&mut self) -> Result<()> {
        // SAFETY: only COM calls on live objects.
        unsafe {
            for i in 0.. {
                let Ok(t) = self.transform.GetOutputAvailableType(0, i) else { break };
                let Ok(format) = t.GetGUID(&MF_MT_SUBTYPE) else { continue };
                if format != MFVideoFormat_NV12 && format != MFVideoFormat_P010 {
                    continue;
                }
                self.transform.SetOutputType(0, &t, 0).map_err(unsupported("decoder output"))?;
                let info = self.transform.GetOutputStreamInfo(0).map_err(unsupported("decoder output"))?;
                self.own_samples = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
                let size = t.GetUINT64(&MF_MT_FRAME_SIZE).map_err(unsupported("decoder output"))?;
                let coded = ((size >> 32) as u32, size as u32);
                let mut layout = Layout {
                    ten_bit: format == MFVideoFormat_P010,
                    coded,
                    left: 0,
                    top: 0,
                    width: coded.0,
                    height: coded.1,
                };
                let mut area = [0u8; size_of::<MFVideoArea>()];
                if t.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, None).is_ok() {
                    let a: MFVideoArea = std::ptr::read_unaligned(area.as_ptr().cast());
                    let (x, y) = (a.OffsetX.value.max(0) as u32, a.OffsetY.value.max(0) as u32);
                    let (w, h) = (a.Area.cx.max(0) as u32, a.Area.cy.max(0) as u32);
                    if w > 0 && h > 0 && x + w <= coded.0 && y + h <= coded.1 {
                        // Chroma has half the size, so it starts on even pixels.
                        (layout.left, layout.top, layout.width, layout.height) = (x & !1, y & !1, w, h);
                    }
                }
                self.layout = Some(layout);
                return Ok(());
            }
        }
        Err(Error::Unsupported("the decoder offers no 4:2:0 pictures".into()))
    }

    /// Takes one picture out. `false` when the decoder wants more input first.
    fn pull(&mut self) -> Result<bool> {
        let e = decode_error("decoder output");
        // SAFETY: the sample is taken back out of the ManuallyDrop exactly
        // once, on every path.
        unsafe {
            let ours = if self.own_samples {
                None
            } else {
                let info = self.transform.GetOutputStreamInfo(0).map_err(&e)?;
                let s = MFCreateSample().map_err(&e)?;
                s.AddBuffer(&MFCreateMemoryBuffer(info.cbSize).map_err(&e)?).map_err(&e)?;
                Some(s)
            };
            let mut data = [MFT_OUTPUT_DATA_BUFFER { pSample: ManuallyDrop::new(ours), ..Default::default() }];
            let mut status = 0;
            let done = self.transform.ProcessOutput(0, &mut data, &mut status);
            let [d] = data;
            drop(ManuallyDrop::into_inner(d.pEvents));
            let sample = ManuallyDrop::into_inner(d.pSample);
            match done {
                Ok(()) => {
                    if let Some(s) = sample {
                        self.take(&s)?;
                    }
                    Ok(true)
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(false),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    self.choose_output()?;
                    Ok(true)
                }
                Err(x) => Err(e(x)),
            }
        }
    }

    fn take(&mut self, sample: &IMFSample) -> Result<()> {
        let e = decode_error("decoded picture");
        // SAFETY: the buffer stays locked while `copy_out` reads the slice made
        // of it, whose length comes from the lock itself.
        unsafe {
            let pts = sample.GetSampleTime().map_err(&e)? / 10 - BIAS;
            if pts < self.skip_before {
                return Ok(());
            }
            let layout = self.layout.ok_or_else(|| Error::Decode("picture before its format".into()))?;
            let buffer = sample.GetBufferByIndex(0).map_err(&e)?;
            let frame = if let Ok(b) = buffer.cast::<IMF2DBuffer2>() {
                let (mut row, mut start) = (std::ptr::null_mut(), std::ptr::null_mut());
                let (mut pitch, mut len) = (0, 0);
                b.Lock2DSize(MF2DBuffer_LockFlags_Read, &mut row, &mut pitch, &mut start, &mut len).map_err(&e)?;
                let data = std::slice::from_raw_parts(start, len as usize);
                let frame = copy_out(data, pitch.max(0) as usize, layout);
                let _ = b.Unlock2D();
                frame
            } else {
                let (mut start, mut len) = (std::ptr::null_mut(), 0);
                buffer.Lock(&mut start, None, Some(&mut len)).map_err(&e)?;
                let data = std::slice::from_raw_parts(start, len as usize);
                let pitch = layout.coded.0 as usize * if layout.ten_bit { 2 } else { 1 };
                let frame = copy_out(data, pitch, layout);
                let _ = buffer.Unlock();
                frame
            };
            let mut frame = frame.ok_or_else(|| Error::Decode("picture smaller than its format".into()))?;
            frame.pts = pts;
            frame.color = self.color;
            self.out.push_back(frame);
        }
        Ok(())
    }

    fn feed(&mut self, pts: Micros) -> Result<()> {
        let e = decode_error("decoder input");
        // SAFETY: the buffer is as long as what is copied into it.
        let sample = unsafe {
            let buffer = MFCreateMemoryBuffer(self.buf.len() as u32).map_err(&e)?;
            let mut to = std::ptr::null_mut();
            buffer.Lock(&mut to, None, None).map_err(&e)?;
            std::ptr::copy_nonoverlapping(self.buf.as_ptr(), to, self.buf.len());
            buffer.Unlock().map_err(&e)?;
            buffer.SetCurrentLength(self.buf.len() as u32).map_err(&e)?;
            let sample = MFCreateSample().map_err(&e)?;
            sample.AddBuffer(&buffer).map_err(&e)?;
            sample.SetSampleTime((pts + BIAS).max(0) * 10).map_err(&e)?;
            sample
        };
        for _ in 0..64 {
            // SAFETY: a COM call on live objects.
            match unsafe { self.transform.ProcessInput(0, &sample, 0) } {
                Ok(()) => {
                    while self.pull()? {}
                    return Ok(());
                }
                Err(x) if x.code() == MF_E_NOTACCEPTING => {
                    self.pull()?;
                }
                Err(x) => return Err(e(x)),
            }
        }
        Err(Error::Decode("the decoder made no progress".into()))
    }
}

/// The visible part of a semi-planar picture. The chroma rows follow however
/// many luma rows the driver allocated, which only the length tells.
fn copy_out(data: &[u8], pitch: usize, l: Layout) -> Option<VideoFrame> {
    let b = if l.ten_bit { 2 } else { 1 };
    if pitch == 0 {
        return None;
    }
    let rows = (data.len() / pitch * 2 / 3).max(l.coded.1 as usize);
    let (w, h) = (l.width as usize, l.height as usize);
    let copy = |first: usize, rows: usize, bytes: usize| {
        let mut v = Vec::with_capacity(rows * bytes);
        for r in 0..rows {
            let at = first + r * pitch + l.left as usize * b;
            v.extend_from_slice(data.get(at..at + bytes)?);
        }
        Some(v)
    };
    let uv_bytes = w.div_ceil(2) * 2 * b;
    let y = copy(l.top as usize * pitch, h, w * b)?;
    let uv = copy((rows + l.top as usize / 2) * pitch, h.div_ceil(2), uv_bytes)?;
    Some(VideoFrame {
        pts: 0,
        width: l.width,
        height: l.height,
        format: if l.ten_bit { PixelFormat::P010 } else { PixelFormat::Nv12 },
        color: ColorSpace::default(),
        full_range: false,
        strides: [w * b, uv_bytes, 0],
        planes: [y, uv, Vec::new()],
        gpu: None,
    })
}

impl VideoDecoder for MediaFoundation {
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
        if let Err(e) = self.feed(p.pts) {
            self.reset();
            return Err(e);
        }
        Ok(())
    }

    fn disposable(&self, p: &Packet) -> bool {
        matches!(self.codec, Codec::H264 | Codec::Hevc)
            && nal::disposable(&p.data, self.len_size, self.codec == Codec::Hevc)
    }

    fn skip_before(&mut self, t: Micros) {
        self.skip_before = t;
    }

    fn receive(&mut self) -> Option<VideoFrame> {
        self.out.pop_front()
    }

    fn drain(&mut self) {
        // SAFETY: messages without arguments.
        let sent = unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)
                .and_then(|()| self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0))
        };
        if let Err(e) = sent {
            log::warn!("decoder drain: {e}");
        }
        loop {
            match self.pull() {
                Ok(true) => {}
                Ok(false) => break,
                Err(e) => {
                    log::warn!("{e}");
                    break;
                }
            }
        }
    }

    fn reset(&mut self) {
        // SAFETY: a message without arguments.
        if let Err(e) = unsafe { self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0) } {
            log::warn!("decoder flush: {e}");
        }
        self.out.clear();
        self.need_params = true;
        self.wait_key = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_visible_part_is_copied() {
        // 4x4 in memory with six bytes a row and two spare rows of luma, of
        // which the lower right 2x2 is to be shown.
        let mut data = vec![0; 6 * 6 + 6 * 3];
        data[2 * 6 + 2..2 * 6 + 4].copy_from_slice(&[1, 2]);
        data[3 * 6 + 2..3 * 6 + 4].copy_from_slice(&[3, 4]);
        data[7 * 6 + 2..7 * 6 + 4].copy_from_slice(&[5, 6]);
        let l = Layout { ten_bit: false, coded: (4, 4), left: 2, top: 2, width: 2, height: 2 };
        let f = copy_out(&data, 6, l).unwrap();
        assert_eq!(f.planes, [vec![1, 2, 3, 4], vec![5, 6], vec![]]);
        assert!(copy_out(&data[..30], 6, l).is_none());
    }
}
