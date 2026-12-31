//! The picture: takes decoded frames to the GPU and turns them into the
//! colours of the screen there.

use std::borrow::Cow;

use velo_core::{Color, Cube, PixelFormat, VideoFrame};

use crate::View;
use crate::fields::Fields;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct Uniforms {
    /// Rows of the YCbCr -> RGB matrix (xyz) and a constant to add (w).
    rows: [[f32; 4]; 3],
    /// Added to (Y, Cb, Cr) before the matrix.
    offset: [f32; 4],
    /// Rows of what is done to the result of the colour table: red, green and
    /// blue (xyz) and a constant to add (w).
    tone: [[f32; 4]; 3],
    /// Quad scale in clip space (letterbox), semi-planar flag, table flag.
    scale: [f32; 4],
    /// Quad centre in clip space, and how far the colours of a texel are from
    /// where the texture has them, in texture coordinates.
    shift: [f32; 4],
    /// 2x2 matrix (row by row) turning screen into texture coordinates.
    turn: [f32; 4],
}

type Matrix = ([[f32; 4]; 3], [f32; 4]);

/// YCbCr -> RGB matrix and offset for samples as the textures give them, 0..1.
fn yuv_matrix(color: Color, format: PixelFormat) -> Matrix {
    // What a texture's 1.0 is and what the largest sample is, in steps of
    // eight bits. Ten bits lie in the low or in the high end of sixteen.
    let (one, most) = match format {
        PixelFormat::I420 | PixelFormat::Nv12 => (255.0, 255.0),
        PixelFormat::I420P10 => (65535.0 / 4.0, 1023.0 / 4.0),
        PixelFormat::P010 => (65535.0 / 256.0, 1023.0 / 4.0),
    };
    let (kr, kb) = color.matrix.weights();
    let kg = 1.0 - kr - kb;
    let (ys, cs, black) =
        if color.full_range { (one / most, one / most, 0.0) } else { (one / 219.0, one / 224.0, 16.0 / one) };
    let rows = [
        [ys, 0.0, 2.0 * (1.0 - kr) * cs, 0.0],
        [ys, -2.0 * kb * (1.0 - kb) / kg * cs, -2.0 * kr * (1.0 - kr) / kg * cs, 0.0],
        [ys, 2.0 * (1.0 - kb) * cs, 0.0, 0.0],
    ];
    (rows, [-black, -128.0 / one, -128.0 / one, 0.0])
}

const SHADER: &str = r#"
struct U {
    rows: array<vec4<f32>, 3>, offset: vec4<f32>, tone: array<vec4<f32>, 3>,
    scale: vec4<f32>, shift: vec4<f32>, turn: vec4<f32>,
};
@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var ty: texture_2d<f32>;
@group(0) @binding(2) var tu: texture_2d<f32>;
@group(0) @binding(3) var tv: texture_2d<f32>;
@group(0) @binding(4) var samp: sampler;
@group(0) @binding(5) var cube: texture_3d<f32>;

struct V { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> };

@vertex
fn vs(@builtin(vertex_index) i: u32) -> V {
    let p = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    var o: V;
    o.pos = vec4<f32>((p * 2.0 - 1.0) * u.scale.xy + u.shift.xy, 0.0, 1.0);
    let q = vec2<f32>(p.x - 0.5, 0.5 - p.y);
    o.uv = vec2<f32>(dot(u.turn.xy, q), dot(u.turn.zw, q)) + 0.5;
    return o;
}

// `Cube::at` of velo-core, which says why it is done like this.
fn table(c: vec3<f32>) -> vec3<f32> {
    let last = i32(textureDimensions(cube).x) - 1;
    let x = c * f32(last);
    let low = min(vec3<i32>(x), vec3<i32>(last - 1));
    let t = x - vec3<f32>(low);
    // The two corners passed on the way from the darkest to the brightest.
    let g = step(t.yzx, t);
    let l = 1.0 - g;
    let second = vec3<i32>(min(g, l.zxy));
    let third = vec3<i32>(max(g, l.zxy));
    let most = max(t.x, max(t.y, t.z));
    let least = min(t.x, min(t.y, t.z));
    let middle = t.x + t.y + t.z - most - least;
    return textureLoad(cube, low, 0).rgb * (1.0 - most)
        + textureLoad(cube, low + second, 0).rgb * (most - middle)
        + textureLoad(cube, low + third, 0).rgb * (middle - least)
        + textureLoad(cube, low + 1, 0).rgb * least;
}

fn plain(uv: vec2<f32>) -> f32 {
    return textureSampleLevel(ty, samp, uv, 0.0).r;
}

// Catmull-Rom: edges stay sharp where plain mixing blurs them. The sampler
// mixes two of the four samples each way; the corners weigh next to nothing.
fn larger(uv: vec2<f32>, size: vec2<f32>) -> f32 {
    let p = uv * size;
    let c = floor(p - 0.5) + 0.5;
    let f = p - c;
    let w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    let w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    let w3 = f * f * (-0.5 + 0.5 * f);
    let w12 = 1.0 - w0 - w3;
    let t0 = (c - 1.0) / size;
    let t12 = (c + w2 / w12) / size;
    let t3 = (c + 2.0) / size;
    let w = vec4<f32>(w12.x * w0.y, w0.x * w12.y, w3.x * w12.y, w12.x * w3.y);
    let m = w12.x * w12.y;
    let sum = m * plain(t12) + w.x * plain(vec2<f32>(t12.x, t0.y)) + w.y * plain(vec2<f32>(t0.x, t12.y))
        + w.z * plain(vec2<f32>(t3.x, t12.y)) + w.w * plain(vec2<f32>(t12.x, t3.y));
    return sum / (m + w.x + w.y + w.z + w.w);
}

// The mean of what lies under a pixel of the screen, looked at in steps of no
// more than a sample. Fewer would leave out some of it, and fine detail
// flickers when it moves.
fn smaller(uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>, ratio: f32) -> f32 {
    let n = clamp(i32(ceil(ratio)), 2, 6);
    var sum = 0.0;
    for (var i = 0; i < n * n; i++) {
        let at = (vec2<f32>(f32(i % n), f32(i / n)) + 0.5) / f32(n) - 0.5;
        sum += plain(uv + dx * at.x + dy * at.y);
    }
    return sum / f32(n * n);
}

@fragment
fn fs(i: V) -> @location(0) vec4<f32> {
    let size = vec2<f32>(textureDimensions(ty));
    let dx = dpdx(i.uv);
    let dy = dpdy(i.uv);
    // Samples of the video for each pixel of the screen, turned or not.
    let step = (abs(dx) + abs(dy)) * size;
    let ratio = max(step.x, step.y);
    var y: f32;
    if (ratio > 1.01) {
        y = smaller(i.uv, dx, dy, ratio);
    } else if (ratio < 0.99) {
        y = larger(i.uv, size);
    } else {
        y = plain(i.uv);
    }
    // The eye sees colours less sharply, and there are fewer samples of them.
    let c = textureSampleLevel(tu, samp, i.uv + u.shift.zw, 0.0).rg;
    let v = textureSampleLevel(tv, samp, i.uv + u.shift.zw, 0.0).r;
    // scale.z = 1: semi-planar (U and V interleaved in one texture).
    let uv = select(vec2<f32>(c.r, v), c, u.scale.z > 0.5);
    let yuv = vec3<f32>(y, uv) + u.offset.xyz;
    let c1 = vec4<f32>(yuv, 1.0);
    var rgb = vec3<f32>(dot(u.rows[0], c1), dot(u.rows[1], c1), dot(u.rows[2], c1));
    // scale.w = 1: colours an ordinary screen does not have, through the table.
    if (u.scale.w > 0.5) {
        let c2 = vec4<f32>(table(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0))), 1.0);
        rgb = vec3<f32>(dot(u.tone[0], c2), dot(u.tone[1], c2), dot(u.tone[2], c2));
    }
    return vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
"#;

struct Planes {
    size: (u32, u32),
    format: PixelFormat,
    /// Imported from a DMA-BUF: not writable, replaced every frame.
    imported: bool,
    textures: [wgpu::Texture; 3],
    /// Buffers pictures from the CPU travel in, made with the first one.
    belt: Option<wgpu::util::StagingBelt>,
    bind: wgpu::BindGroup,
}

/// Draws the current frame of a video, on any target of one format.
pub(crate) struct Picture {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniforms: wgpu::Buffer,
    /// What `uniforms` holds.
    uniforms_are: Option<Uniforms>,
    /// The next frame, not on the GPU yet.
    pending: Option<VideoFrame>,
    planes: Option<Planes>,
    /// The picture before, while they are interlaced; what makes whole ones of
    /// them; and the last one it made, with what the shader reads for it.
    before: Option<Planes>,
    fields: Option<Fields>,
    whole: Option<([wgpu::Texture; 3], wgpu::BindGroup)>,
    /// Decoder pictures on screen now or still being drawn by the GPU.
    held: std::collections::VecDeque<std::sync::Arc<velo_core::DmaBuf>>,
    /// What the numbers of the frame on the GPU stand for.
    color: Color,
    format: PixelFormat,
    /// The colour table on the GPU, and for which colours it is; one point
    /// when there is none.
    cube: wgpu::TextureView,
    cube_is: Color,
    size: (u32, u32),
    has_r16: bool,
    /// 1x1 stand-in for the unused third plane of semi-planar frames.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    dummy: wgpu::Texture,
}

impl Picture {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("yuv"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(SHADER)),
        });
        let tex_entry = |binding, view_dimension| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension,
                multisampled: false,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("yuv"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                tex_entry(1, wgpu::TextureViewDimension::D2),
                tex_entry(2, wgpu::TextureViewDimension::D2),
                tex_entry(3, wgpu::TextureViewDimension::D2),
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                tex_entry(5, wgpu::TextureViewDimension::D3),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("yuv"),
            bind_group_layouts: &[Some(&layout)],
            ..Default::default()
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("yuv"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                targets: &[Some(format.into())],
                compilation_options: Default::default(),
            }),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("yuv"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("yuv"),
            size: std::mem::size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let dummy = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("dummy plane"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        Self {
            device: device.clone(),
            queue: queue.clone(),
            pipeline,
            layout,
            sampler,
            uniforms,
            uniforms_are: None,
            pending: None,
            planes: None,
            before: None,
            fields: None,
            whole: None,
            held: Default::default(),
            color: Color::default(),
            format: PixelFormat::Nv12,
            cube: send_cube(device, queue, None),
            cube_is: Color::default(),
            size: (0, 0),
            has_r16: device.features().contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM),
            dummy,
        }
    }

    /// Size of the latest frame.
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// The frame to draw from now on. It goes to the GPU only with the next
    /// [`Picture::prepare`]: a hidden window spends nothing on pictures.
    pub fn show(&mut self, f: VideoFrame) {
        self.size = (f.width, f.height);
        self.pending = Some(f);
    }

    /// Gets ready for drawing on a target of this size; `false` if there is no
    /// picture.
    pub fn prepare(&mut self, view: View, target: (u32, u32)) -> bool {
        if let Some(f) = self.pending.take() {
            self.upload(&f);
        }
        if self.planes.is_some() {
            self.write_uniforms(view, target);
        }
        self.planes.is_some()
    }

    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        if let Some(p) = &self.planes {
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, self.whole.as_ref().map_or(&p.bind, |w| &w.1), &[]);
            pass.draw(0..4, 0..1);
        }
    }

    /// Lets go of the picture and its memory.
    pub fn forget(&mut self) {
        self.pending = None;
        self.planes = None;
        self.before = None;
        self.whole = None;
        self.held.clear();
    }

    fn ensure_planes(&mut self, f: &VideoFrame) {
        if let Some(p) = &self.planes
            && p.size == (f.width, f.height)
            && p.format == f.format
            && !p.imported
        {
            return;
        }
        use wgpu::TextureFormat as T;
        let (luma, chroma) = match f.format {
            PixelFormat::I420 => (T::R8Unorm, T::R8Unorm),
            PixelFormat::I420P10 => (T::R16Unorm, T::R16Unorm),
            PixelFormat::Nv12 => (T::R8Unorm, T::Rg8Unorm),
            PixelFormat::P010 => (T::R16Unorm, T::Rg16Unorm),
        };
        let make = |w: u32, h: u32, tex_format: wgpu::TextureFormat| {
            self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("plane"),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: tex_format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
                texture_binding_view_dimension: None,
            })
        };
        let (cw, ch) = (f.width.div_ceil(2), f.height.div_ceil(2));
        let textures = if f.format.semi_planar() {
            // The third binding is unused; a 1x1 texture keeps the layout fixed.
            [make(f.width, f.height, luma), make(cw, ch, chroma), make(1, 1, T::R8Unorm)]
        } else {
            [make(f.width, f.height, luma), make(cw, ch, chroma), make(cw, ch, chroma)]
        };
        let bind = self.bind(&textures);
        self.planes = Some(Planes { size: (f.width, f.height), format: f.format, imported: false, textures, belt: None, bind });
    }

    /// Everything the shader reads for a picture with these planes.
    fn bind(&self, planes: &[wgpu::Texture; 3]) -> wgpu::BindGroup {
        let views = planes.each_ref().map(|t| t.create_view(&Default::default()));
        let texture = |binding, view| wgpu::BindGroupEntry { binding, resource: wgpu::BindingResource::TextureView(view) };
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("yuv"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.uniforms.as_entire_binding() },
                texture(1, &views[0]),
                texture(2, &views[1]),
                texture(3, &views[2]),
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                texture(5, &self.cube),
            ],
        })
    }

    /// Whether frames can be shown straight from GPU memory (DMA-BUF).
    #[cfg(not(target_os = "linux"))]
    pub fn supports_dmabuf(&self) -> bool {
        false
    }

    /// Whether frames can be shown straight from GPU memory (DMA-BUF).
    #[cfg(target_os = "linux")]
    pub fn supports_dmabuf(&self) -> bool {
        // SAFETY: only reads the list of enabled extensions.
        let Some(dev) = (unsafe { self.device.as_hal::<wgpu::hal::api::Vulkan>() }) else { return false };
        let ext = dev.enabled_device_extensions();
        let has = |n: &str| ext.iter().any(|e| e.to_str() == Ok(n));
        has("VK_EXT_external_memory_dma_buf") && has("VK_EXT_image_drm_format_modifier") && has("VK_KHR_external_memory_fd")
    }

    #[cfg(target_os = "linux")]
    fn import_plane(
        &self,
        p: &velo_core::DmaBufPlane,
        w: u32,
        h: u32,
        format: wgpu::TextureFormat,
    ) -> Result<wgpu::Texture, String> {
        let fd = p.fd.try_clone().map_err(|e| format!("dup: {e}"))?;
        let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
        let hal_desc = wgpu::hal::TextureDescriptor {
            label: Some("dmabuf plane"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::wgt::TextureUses::RESOURCE,
            memory_flags: wgpu::hal::MemoryFlags::empty(),
            texture_binding_view_dimension: None,
            view_formats: vec![],
        };
        // SAFETY: the fd is a DMA-BUF exported by the VA driver for a picture
        // of this size; offset, pitch and modifier come from the same export.
        let raw = unsafe {
            let dev = self.device.as_hal::<wgpu::hal::api::Vulkan>().ok_or("not Vulkan")?;
            dev.texture_from_dmabuf_fd(fd, &hal_desc, p.modifier, p.pitch, p.offset)
                .map_err(|e| format!("import: {e}"))?
        };
        let desc = wgpu::TextureDescriptor {
            label: Some("dmabuf plane"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
            texture_binding_view_dimension: None,
        };
        // SAFETY: `raw` was created from `desc`; its contents are already
        // valid (decoded), so wgpu must not clear it.
        Ok(unsafe {
            self.device.create_texture_from_hal::<wgpu::hal::api::Vulkan>(
                raw,
                &desc,
                wgpu::wgt::TextureUses::UNINITIALIZED,
                true,
            )
        })
    }

    #[cfg(not(target_os = "linux"))]
    fn upload_dmabuf(&mut self, _: &VideoFrame, _: &velo_core::DmaBuf) -> Result<(), String> {
        Err("DMA-BUFs exist on Linux only".into())
    }

    #[cfg(target_os = "linux")]
    fn upload_dmabuf(&mut self, f: &VideoFrame, d: &velo_core::DmaBuf) -> Result<(), String> {
        use wgpu::TextureFormat as T;
        if d.planes.len() < 2 {
            return Err("DMA-BUF frame without two planes".into());
        }
        let (luma, chroma) = match f.format {
            PixelFormat::P010 if self.has_r16 => (T::R16Unorm, T::Rg16Unorm),
            PixelFormat::Nv12 => (T::R8Unorm, T::Rg8Unorm),
            other => return Err(format!("{other:?} cannot be shown from a DMA-BUF")),
        };
        let y = self.import_plane(&d.planes[0], f.width, f.height, luma)?;
        let uv = self.import_plane(&d.planes[1], f.width.div_ceil(2), f.height.div_ceil(2), chroma)?;
        let textures = [y, uv, self.dummy.clone()];
        let bind = self.bind(&textures);
        // Not worth caching per surface: Mesa ties every imported buffer that is
        // alive to each draw, so drawing would wait for pictures still being
        // decoded (measured: twice the GPU time, no less CPU).
        self.planes = Some(Planes { size: (f.width, f.height), format: f.format, imported: true, textures, belt: None, bind });
        Ok(())
    }

    /// Gets ready for the colours of `f`, which stay the same throughout
    /// almost every video.
    fn set_colors(&mut self, f: &VideoFrame) {
        (self.color, self.format) = (f.color, f.format);
        let same = |a: Color, b: Color| (a.transfer, a.wide) == (b.transfer, b.wide);
        if !same(self.cube_is, f.color) {
            self.cube_is = f.color;
            self.cube = send_cube(&self.device, &self.queue, f.color.cube());
            // They hold on to the table before.
            self.planes = None;
            self.before = None;
            self.whole = None;
        }
    }

    fn upload(&mut self, f: &VideoFrame) {
        self.set_colors(f);
        // Interlaced video of more than eight bits is not made.
        if !f.interlaced || f.format.bytes_per_sample() > 1 {
            (self.before, self.whole) = (None, None);
            return self.send(f);
        }
        // The memory of the picture before the last can be used again.
        std::mem::swap(&mut self.planes, &mut self.before);
        self.send(f);
        let Some(now) = &self.planes else { return };
        let used = if f.format.semi_planar() { 2 } else { 3 };
        let fields = self.fields.get_or_insert_with(|| Fields::new(&self.device));
        let kind = |t: &wgpu::Texture| (t.size(), t.format());
        let same = |t: &[wgpu::Texture; 3]| t.iter().map(kind).eq(now.textures.iter().map(kind));
        if !self.whole.as_ref().is_some_and(|w| same(&w.0)) {
            let planes = fields.planes(&self.device, &now.textures, used);
            let bind = self.bind(&planes);
            self.whole = Some((planes, bind));
        }
        let (Some(fields), Some((whole, _)), Some(now)) = (&self.fields, &self.whole, &self.planes) else { return };
        let before = self.before.as_ref().map(|b| &b.textures).filter(|b| same(b));
        fields.join(&self.device, &self.queue, &now.textures[..used], before, &whole[..used]);
    }

    /// Takes the planes of a picture to the GPU.
    fn send(&mut self, f: &VideoFrame) {
        if let Some(d) = &f.gpu {
            // The shown one, and two before it for draws still in flight. One
            // that is interlaced is drawn once more with the next.
            self.held.push_back(d.clone());
            while self.held.len() > if f.interlaced { 4 } else { 3 } {
                self.held.pop_front();
            }
            if let Err(e) = self.upload_dmabuf(f, d) {
                // Later frames come through the CPU instead.
                log::warn!("zero-copy disabled: {e}");
                velo_core::ZERO_COPY.store(false, std::sync::atomic::Ordering::Relaxed);
                return;
            }
            return;
        }
        if matches!(f.format, PixelFormat::I420P10 | PixelFormat::P010) && !self.has_r16 {
            log::warn!("10-bit frame dropped: GPU lacks 16-bit normalised textures");
            return;
        }
        self.ensure_planes(f);
        let planes = self.planes.as_mut().expect("planes just created");
        send_planes(&self.device, &self.queue, &mut planes.belt, &planes.textures, f);
    }

    fn write_uniforms(&mut self, view: View, target: (u32, u32)) {
        let place = view.place(self.size, target);
        let flag = |on: bool| if on { 1.0 } else { 0.0 };
        let (rows, offset) = yuv_matrix(self.color, self.format);
        // Adjustments are made to what is seen, so after the table if there is
        // one, and else for free within the matrix.
        let table = self.color.cube().is_some();
        // The samples of colour are not in the middle of the four pixels they
        // are for but on their left edge, and in the corner in HDR video.
        let chroma = (self.size.0.div_ceil(2) as f32, self.size.1.div_ceil(2) as f32);
        let corner = if self.color.wide { 0.25 / chroma.1 } else { 0.0 };
        let new = Uniforms {
            rows: if table { rows } else { view.tone.apply(rows) },
            offset,
            tone: view.tone.on_rgb(),
            scale: [place.scale.0, place.scale.1, flag(self.format.semi_planar()), flag(table)],
            shift: [place.shift.0, place.shift.1, 0.25 / chroma.0, corner],
            turn: view.turn.matrix(),
        };
        if self.uniforms_are != Some(new) {
            self.uniforms_are = Some(new);
            self.queue.write_buffer(&self.uniforms, 0, bytemuck::bytes_of(&new));
        }
    }
}

/// Puts a colour table on the GPU; without one, a single point in its place.
fn send_cube(device: &wgpu::Device, queue: &wgpu::Queue, cube: Option<&Cube>) -> wgpu::TextureView {
    let side = if cube.is_some() { Cube::SIDE as u32 } else { 1 };
    // Ten bits for each channel, as many as any screen shows.
    let texels: Vec<u32> = cube.map_or(vec![0], |c| {
        let bits = |v: f32| (v * 1023.0 + 0.5) as u32;
        c.points().iter().map(|&[r, g, b]| bits(r) | bits(g) << 10 | bits(b) << 20 | 3 << 30).collect()
    });
    let size = wgpu::Extent3d { width: side, height: side, depth_or_array_layers: side };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("colour table"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D3,
        format: wgpu::TextureFormat::Rgb10a2Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * side), rows_per_image: Some(side) };
    queue.write_texture(texture.as_image_copy(), bytemuck::cast_slice(&texels), layout, size);
    texture.create_view(&Default::default())
}

/// Copies a picture in memory to the textures of its planes.
fn send_planes(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    belt: &mut Option<wgpu::util::StagingBelt>,
    textures: &[wgpu::Texture; 3],
    f: &VideoFrame,
) {
    const ROW: wgpu::BufferSize = wgpu::BufferSize::new(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as u64).unwrap();
    // Buffers are used again and again: a new one for every picture, as
    // `Queue::write_texture` makes, costs almost twice the time at 4K.
    let whole: usize = f.planes.iter().map(Vec::len).sum();
    let belt = belt.get_or_insert_with(|| {
        wgpu::util::StagingBelt::new(device.clone(), (whole as u64 * 9 / 8).next_multiple_of(ROW.get()))
    });
    let mut enc = device.create_command_encoder(&Default::default());
    let (cw, ch) = (f.width.div_ceil(2), f.height.div_ceil(2));
    let sample = f.format.bytes_per_sample();
    let chroma = if f.format.semi_planar() { 2 * sample } else { sample };
    let sizes = [(f.width, f.height, sample), (cw, ch, chroma), (cw, ch, chroma)];
    let used = if f.format.semi_planar() { 2 } else { 3 };
    for (i, (w, h, pixel)) in sizes.into_iter().enumerate().take(used) {
        let row = w as usize * pixel;
        let pitch = row.next_multiple_of(ROW.get() as usize);
        let Some(size) = wgpu::BufferSize::new((pitch * h as usize) as u64) else { continue };
        let place = belt.allocate(size, ROW);
        let Ok(mut to) = place.get_mapped_range_mut() else { continue };
        for (y, line) in f.planes[i].chunks(f.strides[i]).take(h as usize).enumerate() {
            to.slice(y * pitch..y * pitch + row).copy_from_slice(&line[..row]);
        }
        drop(to);
        let layout = wgpu::TexelCopyBufferLayout {
            offset: place.offset(),
            bytes_per_row: Some(pitch as u32),
            rows_per_image: None,
        };
        enc.copy_buffer_to_texture(
            wgpu::TexelCopyBufferInfo { buffer: place.buffer(), layout },
            textures[i].as_image_copy(),
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
    }
    belt.finish();
    queue.submit([enc.finish()]);
    belt.recall();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard, PoisonError};

    const BT709: Color =
        Color { matrix: velo_core::ColorSpace::Bt709, full_range: false, transfer: velo_core::Transfer::Sdr, wide: false };

    fn apply(m: &Matrix, y: f32, u: f32, v: f32) -> [f32; 3] {
        let s = [y + m.1[0], u + m.1[1], v + m.1[2]];
        m.0.map(|r| r[0] * s[0] + r[1] * s[1] + r[2] * s[2])
    }

    #[test]
    fn limited_range_white_and_black() {
        let m = yuv_matrix(BT709, PixelFormat::I420);
        let white = apply(&m, 235.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0);
        let black = apply(&m, 16.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0);
        for c in white {
            assert!((c - 1.0).abs() < 1e-4);
        }
        for c in black {
            assert!(c.abs() < 1e-4);
        }
    }

    #[test]
    fn bt709_pure_red() {
        // 8-bit limited-range BT.709 red: Y=63, Cb=102, Cr=240.
        let m = yuv_matrix(BT709, PixelFormat::Nv12);
        let [r, g, b] = apply(&m, 63.0 / 255.0, 102.0 / 255.0, 240.0 / 255.0);
        assert!((r - 1.0).abs() < 0.01 && g.abs() < 0.01 && b.abs() < 0.01, "{r} {g} {b}");
    }

    /// White and black are exactly that in every format and range.
    #[test]
    fn the_ends_of_every_range() {
        for (format, low, high, full, grey) in [
            (PixelFormat::I420, 16.0, 235.0, 255.0, 128.0),
            (PixelFormat::I420P10, 64.0, 940.0, 1023.0, 512.0),
            (PixelFormat::P010, 64.0 * 64.0, 940.0 * 64.0, 1023.0 * 64.0, 512.0 * 64.0),
        ] {
            let one = if format == PixelFormat::I420 { 255.0 } else { 65535.0 };
            for (full_range, low, high) in [(false, low, high), (true, 0.0, full)] {
                let m = yuv_matrix(Color { full_range, ..BT709 }, format);
                for (y, want) in [(low, 0.0), (high, 1.0)] {
                    for c in apply(&m, y / one, grey / one, grey / one) {
                        assert!((c - want).abs() < 1e-4, "{format:?} full range {full_range}: {c} instead of {want}");
                    }
                }
            }
        }
    }

    /// A graphics device for one test at a time. The one Windows has for
    /// computers without a card crashes now and then when a second device is
    /// in use while it compiles a shader. The player never has two.
    ///
    /// The guard comes first, for what is declared first is dropped last.
    fn graphics() -> Option<(MutexGuard<'static, ()>, wgpu::Device, wgpu::Queue)> {
        static ALONE: Mutex<()> = Mutex::new(());
        // A test that failed has let go of its device too.
        let alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&Default::default())) else {
            eprintln!("skip: no GPU");
            return None;
        };
        let deep = adapter.features() & wgpu::Features::TEXTURE_FORMAT_16BIT_NORM;
        let wanted = wgpu::DeviceDescriptor { required_features: deep, ..Default::default() };
        let (device, queue) = pollster::block_on(adapter.request_device(&wanted)).unwrap();
        Some((alone, device, queue))
    }

    /// Red, green and blue of every pixel of a picture shown at `target`.
    fn seen(size: (u32, u32), target: (u32, u32), y: impl Fn(u32, u32) -> u8, u: impl Fn(u32, u32) -> u8) -> Option<Vec<[u8; 3]>> {
        let (_alone, device, queue) = graphics()?;
        let screen = wgpu::TextureFormat::Rgba8Unorm;
        let mut picture = Picture::new(&device, &queue, screen);
        let ((w, h), (cw, ch)) = (size, (size.0 / 2, size.1 / 2));
        let fill = |w: u32, h: u32, f: &dyn Fn(u32, u32) -> u8| (0..w * h).map(|i| f(i % w, i / w)).collect::<Vec<u8>>();
        let planes = [fill(w, h, &y), fill(cw, ch, &u), fill(cw, ch, &|_, _| 128)];
        let strides = [w as usize, cw as usize, cw as usize];
        let f = VideoFrame { pts: 0, width: w, height: h, format: PixelFormat::I420, planes, strides, interlaced: false, gpu: None, color: BT709 };
        picture.show(f);
        assert!(picture.prepare(View::default(), target));
        let texture = crate::make_target(&device, screen, target);
        let shot = crate::read_back(&device, &queue, &texture, |pass| picture.draw(pass)).unwrap();
        Some(shot.rgb.as_chunks::<3>().0.to_vec())
    }

    /// Stripes too fine for the screen turn grey; with one sample for each
    /// pixel some of them came out black and others white.
    #[test]
    fn fine_detail_does_not_flicker_in_a_small_window() {
        for width in [300, 500, 640, 730, 820, 1200] {
            let height = width * 9 / 16;
            let stripes = |x: u32, _| if x.is_multiple_of(2) { 16 } else { 235 };
            let Some(got) = seen((1920, 1080), (width, height), stripes, |_, _| 128) else { return };
            let row = &got[(height / 2 * width) as usize..][4..width as usize - 4];
            let (least, most) = (row.iter().map(|p| p[0]).min().unwrap(), row.iter().map(|p| p[0]).max().unwrap());
            assert!(most - least < 90, "{width}: {least} to {most}");
        }
    }

    /// Larger than it is, a picture keeps its brightness, and an edge stays
    /// sharper than mixing the two samples next to it would leave it.
    #[test]
    fn edges_stay_sharp_in_a_large_window() {
        let edge = |x: u32, _| if x < 32 { 60 } else { 180 };
        let Some(got) = seen((64, 64), (512, 512), edge, |_, _| 128) else { return };
        let row: Vec<i32> = got[256 * 512..][..512].iter().map(|p| p[0] as i32).collect();
        let level = |y: i32| ((y - 16) as f32 * 255.0 / 219.0).round() as i32;
        assert!((row[100] - level(60)).abs() <= 1 && (row[400] - level(180)).abs() <= 1, "{} {}", row[100], row[400]);
        let steepest = row.windows(2).map(|w| w[1] - w[0]).max().unwrap();
        // Eight pixels for every sample: plain mixing climbs an eighth each.
        assert!(steepest as f32 > (level(180) - level(60)) as f32 / 8.0 * 1.2, "{steepest}");
    }

    /// Where the colour changes, not half a pixel beside it.
    #[test]
    fn colours_are_where_they_belong() {
        // Blue from the sample on that is on the left edge of pixel 32.
        let Some(got) = seen((64, 64), (64, 64), |_, _| 120, |x, _| if x < 16 { 90 } else { 170 }) else { return };
        let row: Vec<i32> = got[32 * 64..][..64].iter().map(|p| p[2] as i32).collect();
        // Pixel 32 has the new colour in full, 31 is half way, 30 has the old.
        assert!((row[32] - row[40]).abs() <= 1 && (row[30] - row[20]).abs() <= 1, "{:?}", &row[28..36]);
        assert!((row[31] - (row[20] + row[40]) / 2).abs() <= 2, "{:?}", &row[28..36]);
    }

    /// Pictures arrive whole, whatever their width and padding, also when the
    /// buffers they travel in are used again.
    #[test]
    fn pictures_arrive_in_the_textures() {
        let Some((_alone, device, queue)) = graphics() else { return };
        for (width, height, pad) in [(333u32, 77u32, 11usize), (512, 64, 0)] {
            let texture = |w, h| {
                device.create_texture(&wgpu::TextureDescriptor {
                    label: None,
                    size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::R8Unorm,
                    usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                    texture_binding_view_dimension: None,
                })
            };
            let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
            let textures = [texture(width, height), texture(cw, ch), texture(cw, ch)];
            let mut belt = None;
            for round in 0..5u8 {
                let strides = [width as usize + pad, cw as usize + pad, cw as usize + pad];
                let value = |i: usize, at: usize| (at * 7 + i * 50) as u8 ^ round;
                let plane = |i: usize, h: u32| (0..strides[i] * h as usize).map(|at| value(i, at)).collect::<Vec<u8>>();
                let f = VideoFrame {
                    pts: 0,
                    width,
                    height,
                    format: PixelFormat::I420,
                    planes: [plane(0, height), plane(1, ch), plane(2, ch)],
                    strides,
                    interlaced: false,
                    gpu: None,
                    color: BT709,
                };
                send_planes(&device, &queue, &mut belt, &textures, &f);
                for (i, t) in textures.iter().enumerate() {
                    let (w, h) = (t.width() as usize, t.height() as usize);
                    let pitch = w.next_multiple_of(256);
                    let out = device.create_buffer(&wgpu::BufferDescriptor {
                        label: None,
                        size: (pitch * h) as u64,
                        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                        mapped_at_creation: false,
                    });
                    let mut enc = device.create_command_encoder(&Default::default());
                    let layout =
                        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(pitch as u32), rows_per_image: None };
                    let to = wgpu::TexelCopyBufferInfo { buffer: &out, layout };
                    enc.copy_texture_to_buffer(t.as_image_copy(), to, t.size());
                    queue.submit([enc.finish()]);
                    out.slice(..).map_async(wgpu::MapMode::Read, |r| r.unwrap());
                    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
                    let got = out.slice(..).get_mapped_range().unwrap();
                    for y in 0..h {
                        let want: Vec<u8> = (0..w).map(|x| value(i, y * strides[i] + x)).collect();
                        assert_eq!(&got[y * pitch..y * pitch + w], &want[..], "{width}x{height} plane {i} row {y}");
                    }
                }
            }
        }
    }

    /// Where nothing moves an interlaced picture keeps every line; what moves
    /// has straight edges and no comb.
    #[test]
    fn fields_become_whole_pictures() {
        let Some((_alone, device, queue)) = graphics() else { return };
        let screen = wgpu::TextureFormat::Rgba8Unorm;
        let mut picture = Picture::new(&device, &queue, screen);
        let (w, h) = (128usize, 64usize);
        // Fine lines on the left; on the right a bar that is 6 pixels further on
        // in the odd lines, which were taken later.
        let level = |x: usize, y: usize, moment: usize| -> u8 {
            let bar = 66 + moment * 6;
            match x {
                0..64 if y % 4 < 1 => 200,
                0..64 => 60,
                _ if (bar..bar + 12).contains(&x) => 200,
                _ => 60,
            }
        };
        for format in [PixelFormat::I420, PixelFormat::Nv12] {
            picture.forget();
            for n in 0..4 {
                let y = (0..w * h).map(|i| level(i % w, i / w, 2 * n + i / w % 2)).collect();
                let (planes, strides) = match format {
                    PixelFormat::Nv12 => ([y, vec![128; w * h / 2], vec![]], [w, w, 0]),
                    _ => ([y, vec![128; w * h / 4], vec![128; w * h / 4]], [w, w / 2, w / 2]),
                };
                let (width, height) = (w as u32, h as u32);
                picture.show(VideoFrame { pts: 0, width, height, format, planes, strides, interlaced: true, gpu: None, color: BT709 });
                assert!(picture.prepare(View::default(), (width, height)));
                let target = crate::make_target(&device, screen, (width, height));
                let shot = crate::read_back(&device, &queue, &target, |pass| picture.draw(pass)).unwrap();
                let got = |x: usize, y: usize| shot.rgb[(y * w + x) * 3] as i32;
                let light = |v: i32| ((v - 16) as f32 * 255.0 / 219.0).round() as i32;
                for y in 2..h - 4 {
                    for x in (64..w).chain(0..if n > 0 { 64 } else { 0 }) {
                        // All of it as it was when the even lines were taken.
                        let want = light(level(x, y, 2 * n) as i32);
                        assert!((got(x, y) - want).abs() <= 1, "{format:?}, picture {n} at {x}, {y}: {} for {want}", got(x, y));
                    }
                }
            }
        }
    }

    /// The graphics card shows the colours the formulas give, in all formats,
    /// ordinary and HDR.
    #[test]
    fn the_shader_agrees_with_the_formulas() {
        let Some((_alone, device, queue)) = graphics() else { return };
        let deep = device.features() & wgpu::Features::TEXTURE_FORMAT_16BIT_NORM;
        let screen = wgpu::TextureFormat::Rgba8Unorm;
        let mut picture = Picture::new(&device, &queue, screen);
        let hdr = Color { matrix: velo_core::ColorSpace::Bt2020, full_range: false, transfer: velo_core::Transfer::Pq, wide: true };
        for color in [BT709, hdr, Color { full_range: true, ..BT709 }] {
            for format in [PixelFormat::I420, PixelFormat::Nv12, PixelFormat::I420P10, PixelFormat::P010] {
                if format.bytes_per_sample() == 2 && deep.is_empty() {
                    eprintln!("skip {format:?}: not on this GPU");
                    continue;
                }
                for yuv in [[60u16, 128, 128], [120, 100, 150], [170, 140, 110], [200, 90, 135], [16, 128, 128]] {
                    let sample = |v: u16| match format {
                        PixelFormat::I420P10 => (v << 2).to_le_bytes().to_vec(),
                        PixelFormat::P010 => (v << 8).to_le_bytes().to_vec(),
                        _ => vec![v as u8],
                    };
                    let n = format.bytes_per_sample();
                    let [y, u, v] = yuv.map(sample);
                    let (planes, strides) = if format.semi_planar() {
                        ([y.repeat(16), [u, v].concat().repeat(4), vec![]], [4 * n, 4 * n, 0])
                    } else {
                        ([y.repeat(16), u.repeat(4), v.repeat(4)], [4 * n, 2 * n, 2 * n])
                    };
                    picture.show(VideoFrame { pts: 0, width: 4, height: 4, format, planes, strides, interlaced: false, gpu: None, color });
                    assert!(picture.prepare(View::default(), (4, 4)));
                    let target = crate::make_target(&device, screen, (4, 4));
                    let shot = crate::read_back(&device, &queue, &target, |pass| picture.draw(pass)).unwrap();

                    let one = if n == 1 { 255.0 } else { 65535.0 };
                    let [y, u, v] = yuv.map(|v| match format {
                        PixelFormat::I420P10 => (v << 2) as f32 / one,
                        PixelFormat::P010 => (v << 8) as f32 / one,
                        _ => v as f32 / one,
                    });
                    let rgb = apply(&yuv_matrix(color, format), y, u, v).map(|c| c.clamp(0.0, 1.0));
                    let want = color.cube().map_or(rgb, |c| c.at(rgb)).map(|c| (c * 255.0).round() as u8);
                    for (got, want) in shot.rgb.iter().zip(want.iter().cycle()) {
                        assert!(got.abs_diff(*want) <= 1, "{color:?} {format:?} {yuv:?}: {:?}, not {want:?}", &shot.rgb[..3]);
                    }
                }
            }
        }
    }
}
