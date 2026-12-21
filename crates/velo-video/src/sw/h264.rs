//! H.264 on the CPU (rusty_h264, bit-exact with the reference decoder).

use velo_core::{
    ColorSpace, Error, Extradata, Packet, PixelFormat, Result, StreamInfo, VideoDecoder, VideoFrame,
};
use rusty_h264_decoder::Decoder;

use crate::nal;
use crate::reorder::Reorder;

pub struct H264Cpu {
    dec: Decoder,
    /// Length size of NAL prefixes, or `None` if packets are already Annex-B.
    len_size: Option<usize>,
    param_sets: Vec<u8>,
    /// SPS/PPS must precede the first keyframe after a (re)start.
    need_params: bool,
    /// After a reset or an error, nothing is decoded until a keyframe arrives,
    /// so no picture is ever built on missing references.
    wait_key: bool,
    au: Vec<u8>,
    reorder: Reorder,
    color: ColorSpace,
}

impl H264Cpu {
    pub fn new(stream: &StreamInfo) -> Result<Self> {
        let (len_size, param_sets) = match &stream.extradata {
            Extradata::Avcc(rec) => {
                let (n, ps) = nal::parse_avcc(rec)?;
                (Some(n), ps)
            }
            _ => (None, Vec::new()),
        };
        Ok(Self {
            dec: Decoder::new(),
            len_size,
            param_sets,
            need_params: true,
            wait_key: true,
            au: Vec::with_capacity(1 << 16),
            reorder: Reorder::new(4),
            color: if stream.height >= 720 { ColorSpace::Bt709 } else { ColorSpace::Bt601 },
        })
    }
}

impl VideoDecoder for H264Cpu {
    fn name(&self) -> &'static str {
        "h264/cpu"
    }

    fn send(&mut self, p: &Packet) -> Result<()> {
        if self.wait_key {
            if !p.keyframe {
                return Ok(());
            }
            self.wait_key = false;
        }
        self.au.clear();
        if self.need_params {
            self.au.extend_from_slice(&self.param_sets);
            self.need_params = false;
        }
        match self.len_size {
            Some(n) => nal::to_annex_b(&p.data, n, &mut self.au)?,
            None => self.au.extend_from_slice(&p.data),
        }
        match self.dec.decode(&self.au) {
            Ok(Some(f)) => {
                let (w, h) = (f.width, f.height);
                self.reorder.push(VideoFrame {
                    gpu: None,
                    pts: p.pts,
                    width: w as u32,
                    height: h as u32,
                    format: PixelFormat::I420,
                    color: self.color,
                    full_range: false,
                    strides: [w, w / 2, w / 2],
                    planes: [f.y, f.u, f.v],
                });
                Ok(())
            }
            Ok(None) => Ok(()),
            Err(e) => {
                self.reset();
                Err(Error::Decode(format!("h264: {e:?}")))
            }
        }
    }

    fn disposable(&self, p: &Packet) -> bool {
        crate::nal::disposable(&p.data, self.len_size, false)
    }

    fn receive(&mut self) -> Option<VideoFrame> {
        self.reorder.pop()
    }

    fn drain(&mut self) {
        // Frames held back for interlaced pairing come out on flush; they have no
        // packet of their own, so they are dropped rather than given a guessed time.
        while self.dec.flush().is_some() {}
        self.reorder.drain();
    }

    fn reset(&mut self) {
        self.dec = Decoder::new();
        self.reorder.clear();
        self.need_params = true;
        self.wait_key = true;
    }

    fn recycle(&mut self, f: VideoFrame) {
        let [y, u, v] = f.planes;
        self.dec.recycle_frame(rusty_h264_common::YuvFrame {
            width: f.width as usize,
            height: f.height as usize,
            y,
            u,
            v,
        });
    }
}
