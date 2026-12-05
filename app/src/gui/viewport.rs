//! The app's compositor: draws Rune's UI as usual, and the 3D model viewer at its effect slot.
//!
//! The scene is rendered offscreen (4x MSAA, depth buffer) at the slot's device-pixel size, then
//! painted into the slot inside Rune's pass with a textured quad.

use std::collections::HashMap;
use std::sync::Arc;

use rune::compose::{Compositor, DeviceKey, Frame};
use rune::render::EffectSite;
use rune::wgpu;
use rune::wgpu::util::DeviceExt;

use super::State;
use super::model_view::{Camera, FOV_Y, Options, REQUEST, SceneData, VERTEX_FLOATS};

pub const MODEL_SLOT: u32 = 0x3D;

const COLOR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const SAMPLES: u32 = 4;
const BACKGROUND: [f64; 3] = [0.16, 0.17, 0.19];

const SCENE_WGSL: &str = r#"
struct FrameU { view_proj: mat4x4<f32>, eye: vec4<f32>, light: vec4<f32>, opts: vec4<f32> }
struct MatU { colour: vec4<f32>, flags: vec4<f32> }
@group(0) @binding(0) var<uniform> frame: FrameU;
@group(1) @binding(0) var<uniform> mat: MatU;
@group(1) @binding(1) var diffuse: texture_2d<f32>;
@group(1) @binding(2) var lightmap: texture_2d<f32>;
@group(1) @binding(3) var samp: sampler;

struct VIn {
    @location(0) pos: vec3<f32>, @location(1) nrm: vec3<f32>, @location(2) uv: vec2<f32>,
    @location(3) uv2: vec2<f32>, @location(4) col: vec3<f32>,
}
struct VOut {
    @builtin(position) clip: vec4<f32>, @location(0) world: vec3<f32>, @location(1) nrm: vec3<f32>,
    @location(2) uv: vec2<f32>, @location(3) uv2: vec2<f32>, @location(4) col: vec3<f32>,
}

@vertex
fn vs(v: VIn) -> VOut {
    return VOut(frame.view_proj * vec4<f32>(v.pos, 1.0), v.pos, v.nrm, v.uv, v.uv2, v.col);
}

@fragment
fn fs(v: VOut) -> @location(0) vec4<f32> {
    // Textures are stored top-down; texture coordinates have V up.
    let t = textureSample(diffuse, samp, vec2<f32>(v.uv.x, 1.0 - v.uv.y));
    let lm = textureSample(lightmap, samp, vec2<f32>(v.uv2.x, 1.0 - v.uv2.y)).rgb;
    let use_tex = frame.opts.x > 0.5 && mat.flags.x > 0.5;
    var base = mat.colour.rgb * v.col;
    if use_tex {
        if t.a < 0.5 { discard; }
        base = base * t.rgb;
    }
    var n = normalize(v.nrm);
    if dot(n, frame.eye.xyz - v.world) < 0.0 { n = -n; }
    let lambert = 0.42 + 0.62 * max(dot(n, frame.light.xyz), 0.0);
    var shade = vec3<f32>(lambert);
    if frame.opts.y > 0.5 && mat.flags.y > 0.5 {
        shade = lm * 1.35 * (0.75 + 0.25 * lambert);
    }
    return vec4<f32>(clamp(base * shade, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
"#;

const BLIT_WGSL: &str = r#"
// rect: slot in the pass's target pixels; viewport: target size; encoded: write sRGB as-is.
struct Place { rect: vec4<f32>, viewport: vec4<f32> }
@group(0) @binding(0) var<uniform> place: Place;
@group(0) @binding(1) var image: texture_2d<f32>;
@group(0) @binding(2) var filtering: sampler;

struct Out { @builtin(position) position: vec4<f32>, @location(0) uv: vec2<f32> }

@vertex
fn vs(@builtin(vertex_index) i: u32) -> Out {
    let corner = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    let at = (place.rect.xy + corner * place.rect.zw) / place.viewport.xy * 2.0 - 1.0;
    return Out(vec4<f32>(at.x, -at.y, 0.0, 1.0), corner);
}

@fragment
fn fs(in: Out) -> @location(0) vec4<f32> {
    let c = textureSample(image, filtering, in.uv).rgb;
    return vec4<f32>(select(pow(c, vec3<f32>(2.2)), c, place.viewport.z > 0.5), 1.0);
}
"#;

type Mat4 = [f32; 16];

fn mul(a: &Mat4, b: &Mat4) -> Mat4 {
    let mut o = [0.0; 16];
    for c in 0..4 {
        for r in 0..4 {
            o[c * 4 + r] = (0..4).map(|k| a[k * 4 + r] * b[c * 4 + k]).sum();
        }
    }
    o
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn norm(a: [f32; 3]) -> [f32; 3] {
    let l = dot(a, a).sqrt().max(1e-12);
    [a[0] / l, a[1] / l, a[2] / l]
}

/// Eye position of an orbit camera around `target` (Z up).
fn eye_of(c: &Camera) -> [f32; 3] {
    let (sy, cy) = c.yaw.sin_cos();
    let (sp, cp) = c.pitch.sin_cos();
    [c.target[0] + c.distance * cp * cy, c.target[1] + c.distance * cp * sy, c.target[2] + c.distance * sp]
}

fn view_proj(c: &Camera, aspect: f32) -> Mat4 {
    let eye = eye_of(c);
    let f = norm(sub(c.target, eye));
    let s = norm(cross(f, [0.0, 0.0, 1.0]));
    let u = cross(s, f);
    let view: Mat4 = [s[0], u[0], -f[0], 0.0, s[1], u[1], -f[1], 0.0, s[2], u[2], -f[2], 0.0, -dot(s, eye), -dot(u, eye), dot(f, eye), 1.0];
    let near = (c.distance * 0.01).max(0.001);
    let far = c.distance * 50.0 + 2000.0;
    let t = 1.0 / (FOV_Y / 2.0).tan();
    let proj: Mat4 = [t / aspect, 0.0, 0.0, 0.0, 0.0, t, 0.0, 0.0, 0.0, 0.0, far / (near - far), -1.0, 0.0, 0.0, near * far / (near - far), 0.0];
    mul(&proj, &view)
}

fn bytes(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|f| f.to_le_bytes()).collect()
}

struct SceneGpu {
    id: u64,
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    /// One bind group per material, plus a fallback at the end.
    materials: Vec<wgpu::BindGroup>,
}

struct Target {
    size: [u32; 2],
    msaa: wgpu::TextureView,
    resolved: wgpu::TextureView,
    depth: wgpu::TextureView,
    blit_group: wgpu::BindGroup,
}

struct Engine {
    key: DeviceKey,
    pipeline: wgpu::RenderPipeline,
    frame_buf: wgpu::Buffer,
    frame_group: wgpu::BindGroup,
    mat_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    white: wgpu::TextureView,
    blit_module: wgpu::ShaderModule,
    blit_layout: wgpu::BindGroupLayout,
    blit_buf: wgpu::Buffer,
    blit: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
    scene: Option<SceneGpu>,
    target: Option<Target>,
}

fn layout_entry(binding: u32, visibility: wgpu::ShaderStages, ty: wgpu::BindingType) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry { binding, visibility, ty, count: None }
}

fn uniform_entry(binding: u32, visibility: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    layout_entry(binding, visibility, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None })
}

fn texture_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    layout_entry(
        binding,
        wgpu::ShaderStages::FRAGMENT,
        wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
    )
}

fn make_texture(device: &wgpu::Device, queue: &wgpu::Queue, w: u32, h: u32, rgba: &[u8]) -> wgpu::TextureView {
    let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("model texture"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        rgba,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * w), rows_per_image: Some(h) },
        size,
    );
    texture.create_view(&Default::default())
}

impl Engine {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue, key: DeviceKey) -> Engine {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("model"), source: wgpu::ShaderSource::Wgsl(SCENE_WGSL.into()) });
        let frame_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("model frame"),
            entries: &[uniform_entry(0, wgpu::ShaderStages::VERTEX_FRAGMENT)],
        });
        let mat_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("model material"),
            entries: &[
                uniform_entry(0, wgpu::ShaderStages::FRAGMENT),
                texture_entry(1),
                texture_entry(2),
                layout_entry(3, wgpu::ShaderStages::FRAGMENT, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)),
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("model"),
            bind_group_layouts: &[Some(&frame_layout), Some(&mat_layout)],
            immediate_size: 0,
        });
        let attrs = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x2, 3 => Float32x2, 4 => Float32x3];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("model"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: (VERTEX_FLOATS * 4) as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &attrs,
                })],
            },
            fragment: Some(wgpu::FragmentState { module: &module, entry_point: Some("fs"), compilation_options: Default::default(), targets: &[Some(COLOR.into())] }),
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleList, cull_mode: None, ..Default::default() },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: wgpu::MultisampleState { count: SAMPLES, ..Default::default() },
            multiview_mask: None,
            cache: None,
        });
        let frame_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("model frame"),
            size: 112,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let frame_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("model frame"),
            layout: &frame_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: frame_buf.as_entire_binding() }],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let white = make_texture(device, queue, 1, 1, &[255, 255, 255, 255]);
        let blit_module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("model blit"), source: wgpu::ShaderSource::Wgsl(BLIT_WGSL.into()) });
        let blit_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("model blit"),
            entries: &[
                uniform_entry(0, wgpu::ShaderStages::VERTEX_FRAGMENT),
                texture_entry(1),
                layout_entry(2, wgpu::ShaderStages::FRAGMENT, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)),
            ],
        });
        let blit_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("model blit"),
            size: 32,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Engine { key, pipeline, frame_buf, frame_group, mat_layout, sampler, white, blit_module, blit_layout, blit_buf, blit: HashMap::new(), scene: None, target: None }
    }

    fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, scene: &SceneData) {
        let vertices = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("model vertices"),
            contents: &bytes(if scene.vertices.is_empty() { &[0.0; VERTEX_FLOATS] } else { &scene.vertices }),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let idx: Vec<u8> = scene.indices.iter().flat_map(|i| i.to_le_bytes()).collect();
        let indices = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("model indices"),
            contents: if idx.is_empty() { &[0; 4] } else { &idx },
            usage: wgpu::BufferUsages::INDEX,
        });
        let textures: Vec<wgpu::TextureView> = scene.textures.iter().map(|(w, h, rgba)| make_texture(device, queue, *w, *h, rgba)).collect();
        let group = |colour: [f32; 4], diffuse: Option<usize>, lightmap: Option<usize>| {
            let flags = [diffuse.is_some() as u8 as f32, lightmap.is_some() as u8 as f32, 0.0, 0.0];
            let mut data = colour.to_vec();
            data.extend_from_slice(&flags);
            let buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("model material"),
                contents: &bytes(&data),
                usage: wgpu::BufferUsages::UNIFORM,
            });
            let view = |i: Option<usize>| i.and_then(|i| textures.get(i)).unwrap_or(&self.white);
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("model material"),
                layout: &self.mat_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(view(diffuse)) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(view(lightmap)) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                ],
            })
        };
        let mut materials: Vec<wgpu::BindGroup> = scene.materials.iter().map(|m| group(m.colour, m.diffuse, m.lightmap)).collect();
        materials.push(group([0.8, 0.8, 0.8, 1.0], None, None));
        self.scene = Some(SceneGpu { id: scene.id, vertices, indices, materials });
    }

    fn ensure_target(&mut self, device: &wgpu::Device, size: [u32; 2]) {
        if self.target.as_ref().is_some_and(|t| t.size == size) {
            return;
        }
        let tex = |format, samples, usage| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some("model target"),
                    size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: samples,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        let msaa = tex(COLOR, SAMPLES, wgpu::TextureUsages::RENDER_ATTACHMENT);
        let resolved = tex(COLOR, 1, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING);
        let depth = tex(DEPTH, SAMPLES, wgpu::TextureUsages::RENDER_ATTACHMENT);
        let blit_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("model blit"),
            layout: &self.blit_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.blit_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&resolved) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        });
        self.target = Some(Target { size, msaa, resolved, depth, blit_group });
    }

    fn render(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, scene: &Arc<SceneData>, camera: &Camera, options: &Options, size: [u32; 2]) {
        if self.scene.as_ref().map(|s| s.id) != Some(scene.id) {
            self.upload(device, queue, scene);
        }
        self.ensure_target(device, size);
        let eye = eye_of(camera);
        let vp = view_proj(camera, size[0] as f32 / size[1] as f32);
        // Light from over the viewer's shoulder.
        let light = norm([eye[0] - camera.target[0], eye[1] - camera.target[1], eye[2] - camera.target[2] + camera.distance * 1.5]);
        let mut u = vp.to_vec();
        u.extend_from_slice(&[eye[0], eye[1], eye[2], 1.0, light[0], light[1], light[2], 0.0]);
        u.extend_from_slice(&[options.textures as u8 as f32, options.lightmaps as u8 as f32, 0.0, 0.0]);
        queue.write_buffer(&self.frame_buf, 0, &bytes(&u));

        let (Some(t), Some(g)) = (self.target.as_ref(), self.scene.as_ref()) else { return };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("model"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &t.msaa,
                depth_slice: None,
                resolve_target: Some(&t.resolved),
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color { r: BACKGROUND[0], g: BACKGROUND[1], b: BACKGROUND[2], a: 1.0 }),
                    store: wgpu::StoreOp::Discard,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &t.depth,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Discard }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.frame_group, &[]);
        pass.set_vertex_buffer(0, g.vertices.slice(..));
        pass.set_index_buffer(g.indices.slice(..), wgpu::IndexFormat::Uint32);
        let fallback = g.materials.len() - 1;
        for d in &scene.draws {
            if d.sky && !options.sky {
                continue;
            }
            pass.set_bind_group(1, &g.materials[d.material.min(fallback)], &[]);
            pass.draw_indexed(d.first_index..d.first_index + d.index_count, d.base_vertex, 0..1);
        }
    }

    fn paint(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, pass: &mut wgpu::RenderPass<'_>, site: &EffectSite<'_>, rect: [f32; 4]) {
        let Some(t) = self.target.as_ref() else { return };
        let module = &self.blit_module;
        let layout = &self.blit_layout;
        let pipeline = self.blit.entry(site.format).or_insert_with(|| {
            let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(layout)], immediate_size: 0 });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("model blit"),
                layout: Some(&pl),
                vertex: wgpu::VertexState { module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                fragment: Some(wgpu::FragmentState { module, entry_point: Some("fs"), compilation_options: Default::default(), targets: &[Some(site.format.into())] }),
                primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        });
        let place = [
            rect[0] - site.origin[0],
            rect[1] - site.origin[1],
            rect[2],
            rect[3],
            site.size[0] as f32,
            site.size[1] as f32,
            site.srgb_blend as u8 as f32,
            0.0,
        ];
        queue.write_buffer(&self.blit_buf, 0, &bytes(&place));
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &t.blit_group, &[]);
        pass.draw(0..4, 0..1);
    }
}

#[derive(Default)]
pub struct ModelCompositor {
    engine: Option<Engine>,
}

impl Compositor<State> for ModelCompositor {
    fn render(&mut self, f: &mut Frame<'_, State>) {
        let slot = f.effect_slot(MODEL_SLOT).map(|s| s.rect);
        let request = slot.and_then(|_| REQUEST.lock().ok().and_then(|r| r.as_ref().map(|r| (Arc::clone(&r.scene), r.camera, r.options))));
        let (Some(rect), Some((scene, camera, options))) = (slot, request) else {
            // Nothing 3D on screen: free the offscreen target, keep pipelines.
            if let Some(e) = &mut self.engine {
                e.target = None;
            }
            return f.draw_ui();
        };
        if self.engine.as_ref().map(|e| e.key) != Some(f.device_key()) {
            self.engine = Some(Engine::new(f.device, f.queue, f.device_key()));
        }
        let engine = self.engine.as_mut().expect("engine");
        let size = [(rect[2].round() as u32).clamp(1, 8192), (rect[3].round() as u32).clamp(1, 8192)];
        let (device, queue) = (f.device, f.queue);
        engine.render(device, queue, f.encoder, &scene, &camera, &options, size);

        let clear = f.rt.clear_color();
        f.ui.set_fade_stops(f.rt.fade_stops());
        f.ui.prepare(device, queue, &mut f.rt.text.atlas, &f.rt.instances, f.size);
        f.ui.draw_with(f.encoder, f.target, clear, &mut |pass, site| {
            if site.mark == MODEL_SLOT {
                engine.paint(device, queue, pass, site, rect);
            }
        });
    }

    fn release_gpu(&mut self) {
        self.engine = None;
    }
}
