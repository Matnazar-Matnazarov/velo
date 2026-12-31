//! Interlaced pictures: the even lines show one moment and the odd ones the
//! next, so whatever moves has edges like a comb. This makes one whole picture
//! of the two, on the graphics card.
//!
//! The even lines stay. An odd line stays where nothing moves; elsewhere it is
//! drawn anew from the lines above and below, but never further from what was
//! there than the movement explains. This is the idea of the filters "yadif"
//! and "bwdif", without the picture after, which would have to be waited for.
//! Measured on known video it comes as close to the original as "bwdif".

use std::borrow::Cow;

use wgpu::TextureFormat;

const SHADER: &str = r#"
@group(0) @binding(0) var now: texture_2d<f32>;
@group(0) @binding(1) var before: texture_2d<f32>;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, 0.0, 1.0);
}

@fragment
fn fs(@builtin(position) place: vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<i32>(place.xy);
    let here = textureLoad(now, at, 0);
    if ((at.y & 1) == 0) {
        return here;
    }
    let size = vec2<i32>(textureDimensions(now));
    // The nearest lines of the other field, and the next ones after those. At
    // the edges the nearest there is.
    let up = at.y - 1;
    let down = select(up, at.y + 1, at.y + 1 < size.y);
    let far_up = max(up - 2, 0);
    let far_down = select(down, down + 2, down + 2 < size.y);
    let u = textureLoad(now, vec2<i32>(at.x, up), 0);
    let d = textureLoad(now, vec2<i32>(at.x, down), 0);
    let far = textureLoad(now, vec2<i32>(at.x, far_up), 0) + textureLoad(now, vec2<i32>(at.x, far_down), 0);
    // A curve through the four of them; a straight line would blur.
    let guess = 0.62 * (u + d) - 0.12 * far;
    if (any(vec2<i32>(textureDimensions(before)) != size)) {
        // There was no picture before.
        return guess;
    }
    let old = textureLoad(before, at, 0);
    let old_u = textureLoad(before, vec2<i32>(at.x, up), 0);
    let old_d = textureLoad(before, vec2<i32>(at.x, down), 0);
    // This line was seen half a picture before the others and half a picture
    // after them: between those lies what belongs here.
    let middle = (here + old) * 0.5;
    let moved = max(abs(here - old), abs(u - old_u) + abs(d - old_d)) * 0.5;
    // Something quick can be here both times and still not in between. Then
    // this line stands out from its neighbours, and more than the lines like
    // it above and below do. Fine detail that is still does so as well, which
    // is why this counts only where something moves.
    let line_up = vec2<i32>(at.x, max(at.y - 2, 1));
    let line_down = vec2<i32>(at.x, select(at.y, at.y + 2, at.y + 2 < size.y));
    let above = (textureLoad(now, line_up, 0) + textureLoad(before, line_up, 0)) * 0.5 - u;
    let below = (textureLoad(now, line_down, 0) + textureLoad(before, line_down, 0)) * 0.5 - d;
    let most = max(max(middle - u, middle - d), min(above, below));
    let least = min(min(middle - u, middle - d), max(above, below));
    let comb = max(max(least, -most), vec4<f32>(0.0));
    let reach = max(moved, comb * smoothstep(vec4<f32>(0.004), vec4<f32>(0.02), moved));
    return clamp(guess, middle - reach, middle + reach);
}
"#;

pub(crate) struct Fields {
    layout: wgpu::BindGroupLayout,
    /// For planes with one value for each sample and with two.
    pipelines: [wgpu::RenderPipeline; 2],
    /// Stands for the picture before when there is none.
    nothing: wgpu::Texture,
}

const FORMATS: [TextureFormat; 2] = [TextureFormat::R8Unorm, TextureFormat::Rg8Unorm];

fn texture(device: &wgpu::Device, size: wgpu::Extent3d, format: TextureFormat) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("whole picture"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
        texture_binding_view_dimension: None,
    })
}

impl Fields {
    pub fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("fields"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(SHADER)),
        });
        let plane = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("fields"),
            entries: &[plane(0), plane(1)],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("fields"),
            bind_group_layouts: &[Some(&layout)],
            ..Default::default()
        });
        let pipelines = FORMATS.map(|format| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("fields"),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                primitive: Default::default(),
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
            })
        });
        let one = wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 };
        Self { layout, pipelines, nothing: texture(device, one, TextureFormat::R8Unorm) }
    }

    /// Planes for whole pictures like `like`, of which the first `used` count.
    pub fn planes(&self, device: &wgpu::Device, like: &[wgpu::Texture; 3], used: usize) -> [wgpu::Texture; 3] {
        std::array::from_fn(|i| match &like[i] {
            t if i < used => texture(device, t.size(), t.format()),
            t => t.clone(),
        })
    }

    /// Makes whole planes in `to` out of `now` and the picture before it.
    pub fn join(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        now: &[wgpu::Texture],
        before: Option<&[wgpu::Texture; 3]>,
        to: &[wgpu::Texture],
    ) {
        let mut enc = device.create_command_encoder(&Default::default());
        for (i, (now, to)) in now.iter().zip(to).enumerate() {
            let Some(kind) = FORMATS.iter().position(|f| *f == now.format()) else { continue };
            let views = [now, before.map_or(&self.nothing, |b| &b[i])].map(|t| t.create_view(&Default::default()));
            let entry = |i: usize| wgpu::BindGroupEntry {
                binding: i as u32,
                resource: wgpu::BindingResource::TextureView(&views[i]),
            };
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("fields"),
                layout: &self.layout,
                entries: &[entry(0), entry(1)],
            });
            let to = to.create_view(&Default::default());
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("fields"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &to,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.pipelines[kind]);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        queue.submit([enc.finish()]);
    }
}
