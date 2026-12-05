//! GPU state: device, pipelines, screen targets, shadow maps and the post-processing chain.
//!
//! Frame: shadow cascades -> opaque G-buffer (direct, ambient) -> SSAO + blur -> composite
//! (ambient * AO, sky, fog) -> transparent OIT accumulation -> OIT resolve -> bloom -> tone map
//! -> overlay.

use crate::cache::{self, Cache};
use crate::{Args, M4};
use anyhow::{Context, Result};
use std::sync::Arc;
use std::time::Instant;
use wgpu::util::DeviceExt;
use winit::window::Window;

pub const VERTEX_BYTES: u64 = 20;
pub const SPLAT_BYTES: u64 = 44;
pub const HDR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
pub const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
pub const ALBEDO: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
pub const NORMAL: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
pub const ORM: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
pub const SHADOW_SIZE: u32 = 2048;
pub const CASCADES: usize = 4;
pub const BLOOM_LEVELS: usize = 6;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Globals {
    pub viewproj: M4,
    pub inv_viewproj: M4,
    pub shadow: [M4; CASCADES],
    pub sun: [f32; 4],
    pub sun_color: [f32; 4],
    pub cam: [f32; 4],
    pub params: [f32; 4],
    pub cascades: [f32; 4],
    pub cascade_r: [f32; 4],
    pub misc: [f32; 4],
    pub screen: [f32; 4],
    pub fog: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Push {
    pub origin: [f32; 4],
    pub info: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct OVert {
    pub p: [f32; 2],
    pub c: [f32; 4],
}

/// GPU time of the whole frame via timestamp queries; slots are read back a few frames later.
pub struct Timer {
    pub slots: Vec<TimerSlot>,
    next: usize,
    period_ns: f32,
}

pub struct TimerSlot {
    pub qs: wgpu::QuerySet,
    pub resolve: wgpu::Buffer,
    pub read: wgpu::Buffer,
    pub state: Arc<std::sync::atomic::AtomicU8>, // 0 free, 1 in flight, 2 mapped
}

impl Timer {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue, enabled: bool) -> Timer {
        let slots = if enabled {
            (0..4)
                .map(|_| TimerSlot {
                    qs: device.create_query_set(&wgpu::QuerySetDescriptor { label: None, ty: wgpu::QueryType::Timestamp, count: 2 }),
                    resolve: device.create_buffer(&wgpu::BufferDescriptor {
                        label: None,
                        size: 16,
                        usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                        mapped_at_creation: false,
                    }),
                    read: device.create_buffer(&wgpu::BufferDescriptor {
                        label: None,
                        size: 16,
                        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                        mapped_at_creation: false,
                    }),
                    state: Arc::new(std::sync::atomic::AtomicU8::new(0)),
                })
                .collect()
        } else {
            Vec::new()
        };
        Timer { slots, next: 0, period_ns: queue.get_timestamp_period() }
    }
    pub fn collect(&mut self, device: &wgpu::Device) -> Option<f32> {
        use std::sync::atomic::Ordering::*;
        device.poll(wgpu::Maintain::Poll);
        let mut out = None;
        for s in &self.slots {
            if s.state.load(Acquire) == 2 {
                {
                    let d = s.read.slice(..).get_mapped_range();
                    let a = u64::from_le_bytes(d[0..8].try_into().unwrap());
                    let b = u64::from_le_bytes(d[8..16].try_into().unwrap());
                    if b > a {
                        out = Some((b - a) as f32 * self.period_ns / 1e6);
                    }
                }
                s.read.unmap();
                s.state.store(0, Release);
            }
        }
        out
    }
    /// free slot for this frame, if any
    pub fn take(&mut self) -> Option<usize> {
        let n = self.slots.len();
        (0..n).map(|i| (self.next + i) % n.max(1)).find(|&i| self.slots[i].state.load(std::sync::atomic::Ordering::Acquire) == 0).inspect(|&i| self.next = (i + 1) % n)
    }
}

fn quad_indices(quads: u32) -> Vec<u32> {
    let mut v = Vec::with_capacity(quads as usize * 6);
    for q in 0..quads {
        let b = q * 4;
        v.extend_from_slice(&[b, b + 1, b + 2, b, b + 2, b + 3]);
    }
    v
}

fn tex(device: &wgpu::Device, label: &str, w: u32, h: u32, format: wgpu::TextureFormat, layers: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width: w.max(1), height: h.max(1), depth_or_array_layers: layers },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    })
}

fn view(t: &wgpu::Texture) -> wgpu::TextureView {
    t.create_view(&Default::default())
}

/// Screen-size targets and the bind groups of the passes that read them.
pub struct Targets {
    pub depth: wgpu::TextureView,
    pub albedo: wgpu::TextureView,
    pub normal: wgpu::TextureView,
    pub emis: wgpu::TextureView,
    pub orm: wgpu::TextureView,
    pub ao: wgpu::TextureView,
    pub ao_blur: wgpu::TextureView,
    pub hdr: wgpu::TextureView,
    pub accum: wgpu::TextureView,
    pub reveal: wgpu::TextureView,
    pub bloom: Vec<wgpu::TextureView>,
    pub bg_ssao: [wgpu::BindGroup; 2],
    pub bg_blur: [wgpu::BindGroup; 2],
    pub bg_composite: [wgpu::BindGroup; 2],
    pub bg_resolve: [wgpu::BindGroup; 2],
    pub bg_down: Vec<[wgpu::BindGroup; 2]>,
    pub bg_up: Vec<[wgpu::BindGroup; 2]>,
    pub bg_tonemap: [wgpu::BindGroup; 2],
}

pub struct Post {
    pub ssao: wgpu::RenderPipeline,
    pub blur: wgpu::RenderPipeline,
    pub composite: wgpu::RenderPipeline,
    pub resolve: wgpu::RenderPipeline,
    pub down: wgpu::RenderPipeline,
    pub up: wgpu::RenderPipeline,
    pub tonemap: wgpu::RenderPipeline,
    pub lin: wgpu::Sampler,
    pub shadow_all: wgpu::TextureView,
    pub cmp: wgpu::Sampler,
}

pub struct Gpu {
    pub window: Arc<Window>,
    pub surface: wgpu::Surface<'static>,
    pub device: Arc<wgpu::Device>,
    pub queue: wgpu::Queue,
    pub config: wgpu::SurfaceConfiguration,
    pub opaque: wgpu::RenderPipeline,
    pub trans: wgpu::RenderPipeline,
    pub shadow: wgpu::RenderPipeline,
    pub splat: wgpu::RenderPipeline,
    pub splat_shadow: wgpu::RenderPipeline,
    pub overlay: wgpu::RenderPipeline,
    pub bind: wgpu::BindGroup,
    pub bind_shadow: wgpu::BindGroup,
    pub globals: wgpu::Buffer,
    pub index: wgpu::Buffer,
    pub overlay_buf: wgpu::Buffer,
    pub shadow_layers: Vec<wgpu::TextureView>,
    pub pages: u32,
    pub pbr_pages: u32,
    pub has_pbr: bool,
    pub copy_src: bool,
    pub timer: Timer,
    pub post: Post,
    pub t: Targets,
}

/// Bind groups 0 (globals, or empty when the pass does not read them) and 1 for an auto-layout pipeline.
fn bg(device: &wgpu::Device, p: &wgpu::RenderPipeline, globals: Option<&wgpu::Buffer>, entries: &[(u32, wgpu::BindingResource)]) -> [wgpu::BindGroup; 2] {
    let ge: Vec<wgpu::BindGroupEntry> = globals.map(|b| wgpu::BindGroupEntry { binding: 0, resource: b.as_entire_binding() }).into_iter().collect();
    let g0 = device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout: &p.get_bind_group_layout(0), entries: &ge });
    let e: Vec<wgpu::BindGroupEntry> = entries.iter().map(|(b, r)| wgpu::BindGroupEntry { binding: *b, resource: r.clone() }).collect();
    let g1 = device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout: &p.get_bind_group_layout(1), entries: &e });
    [g0, g1]
}

impl Targets {
    fn new(device: &wgpu::Device, post: &Post, globals: &wgpu::Buffer, w: u32, h: u32) -> Targets {
        let (hw, hh) = (w.div_ceil(2), h.div_ceil(2));
        let depth = view(&tex(device, "depth", w, h, DEPTH, 1));
        let albedo = view(&tex(device, "albedo", w, h, ALBEDO, 1));
        let normal = view(&tex(device, "normal", w, h, NORMAL, 1));
        let emis = view(&tex(device, "emission", w, h, HDR, 1));
        let orm = view(&tex(device, "orm", w, h, ORM, 1));
        let ao = view(&tex(device, "ao", hw, hh, wgpu::TextureFormat::R8Unorm, 1));
        let ao_blur = view(&tex(device, "ao blur", hw, hh, wgpu::TextureFormat::R8Unorm, 1));
        let hdr = view(&tex(device, "hdr", w, h, HDR, 1));
        let accum = view(&tex(device, "oit accum", w, h, HDR, 1));
        let reveal = view(&tex(device, "oit reveal", w, h, wgpu::TextureFormat::R16Float, 1));
        let bloom: Vec<wgpu::TextureView> = (0..BLOOM_LEVELS).map(|i| view(&tex(device, "bloom", (w >> (i + 1)).max(1), (h >> (i + 1)).max(1), HDR, 1))).collect();
        use wgpu::BindingResource::{Sampler, TextureView as TV};
        let lin = &post.lin;
        let bg_ssao = bg(device, &post.ssao, Some(globals), &[(0, TV(&depth))]);
        let bg_blur = bg(device, &post.blur, None, &[(0, TV(&depth)), (1, TV(&ao))]);
        let bg_composite = bg(
            device,
            &post.composite,
            Some(globals),
            &[
                (0, TV(&depth)),
                (1, TV(&ao_blur)),
                (2, TV(&albedo)),
                (3, TV(&normal)),
                (4, Sampler(lin)),
                (9, TV(&emis)),
                (10, TV(&orm)),
                (20, TV(&post.shadow_all)),
                (21, Sampler(&post.cmp)),
            ],
        );
        let bg_resolve = bg(device, &post.resolve, None, &[(5, TV(&accum)), (6, TV(&reveal))]);
        let bg_down = (0..BLOOM_LEVELS).map(|i| bg(device, &post.down, None, &[(4, Sampler(lin)), (7, TV(if i == 0 { &hdr } else { &bloom[i - 1] }))])).collect();
        // up i: reads bloom[i + 1], adds onto bloom[i]
        let bg_up = (0..BLOOM_LEVELS - 1).map(|i| bg(device, &post.up, None, &[(4, Sampler(lin)), (7, TV(&bloom[i + 1]))])).collect();
        let bg_tonemap = bg(device, &post.tonemap, Some(globals), &[(4, Sampler(lin)), (7, TV(&bloom[0])), (8, TV(&hdr))]);
        Targets { depth, albedo, normal, emis, orm, ao, ao_blur, hdr, accum, reveal, bloom, bg_ssao, bg_blur, bg_composite, bg_resolve, bg_down, bg_up, bg_tonemap }
    }
}

fn full_pipeline(device: &wgpu::Device, module: &wgpu::ShaderModule, fs: &str, format: wgpu::TextureFormat, blend: Option<wgpu::BlendState>) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(fs),
        layout: None,
        vertex: wgpu::VertexState { module, entry_point: Some("vs_full"), buffers: &[], compilation_options: Default::default() },
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(fs),
            targets: &[Some(wgpu::ColorTargetState { format, blend, write_mask: wgpu::ColorWrites::ALL })],
            compilation_options: Default::default(),
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview: None,
        cache: None,
    })
}

impl Gpu {
    pub fn new(window: Arc<Window>, cache: &Cache, args: &Args) -> Result<Gpu> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor { backends: wgpu::Backends::PRIMARY, ..Default::default() });
        let surface = instance.create_surface(window.clone())?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
        }))
        .context("no GPU adapter")?;
        println!("adapter: {:?}", adapter.get_info());
        let supported_features = adapter.features();
        if !supported_features.contains(wgpu::Features::PUSH_CONSTANTS) {
            anyhow::bail!("GPU adapter {:?} does not support PUSH_CONSTANTS", adapter.get_info().name);
        }
        let adapter_limits = adapter.limits();
        if adapter_limits.max_push_constant_size < 32 {
            anyhow::bail!("GPU adapter max_push_constant_size ({}) < 32", adapter_limits.max_push_constant_size);
        }
        let limits = wgpu::Limits { max_push_constant_size: 32, ..adapter_limits };
        let ts = supported_features.contains(wgpu::Features::TIMESTAMP_QUERY);
        let feats = wgpu::Features::PUSH_CONSTANTS | if ts { wgpu::Features::TIMESTAMP_QUERY } else { wgpu::Features::empty() };
        let (device, queue) = pollster::block_on(
            adapter.request_device(&wgpu::DeviceDescriptor { label: None, required_features: feats, required_limits: limits, memory_hints: wgpu::MemoryHints::Performance }, None),
        )?;
        let size = window.inner_size();
        let caps = surface.get_capabilities(&adapter);
        let format = caps.formats.iter().copied().find(|f| f.is_srgb()).or_else(|| caps.formats.first().copied()).context("surface reported no texture formats")?;
        let alpha_mode = caps.alpha_modes.first().copied().context("surface reported no alpha modes")?;
        let copy_src = caps.usages.contains(wgpu::TextureUsages::COPY_SRC);
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | if copy_src { wgpu::TextureUsages::COPY_SRC } else { wgpu::TextureUsages::empty() },
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: if args.vsync { wgpu::PresentMode::AutoVsync } else { wgpu::PresentMode::AutoNoVsync },
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: vec![],
        };
        surface.configure(&device, &config);

        // atlas
        let t = Instant::now();
        let atlas = cache::read_atlas(&args.dir)?;
        let ps = atlas.tile * atlas.per_row;
        let atex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("atlas"),
            size: wgpu::Extent3d { width: ps, height: ps, depth_or_array_layers: atlas.pages * 2 },
            mip_level_count: atlas.mips,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        for (m, data) in atlas.levels.iter().enumerate() {
            let s = ps >> m;
            queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &atex, mip_level: m as u32, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                data,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * s), rows_per_image: Some(s) },
                wgpu::Extent3d { width: s, height: s, depth_or_array_layers: atlas.pages * 2 },
            );
        }
        let tex_view = atex.create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::D2Array), ..Default::default() });
        println!("atlas: {} materials, {} pages, {:.0} ms", cache.materials.len(), atlas.pages, t.elapsed().as_secs_f64() * 1e3);

        // LabPBR atlas (optional; 1x1x2 neutral fallback when absent)
        let pbr_atlas = cache::read_pbr_atlas(&args.dir)?;
        let (pbr_tex, pbr_pages, has_pbr) = match pbr_atlas {
            Some(pa) => {
                let pps = pa.tile * pa.per_row;
                let ptex = device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("atlas_pbr"),
                    size: wgpu::Extent3d { width: pps, height: pps, depth_or_array_layers: pa.pages * 2 },
                    mip_level_count: pa.mips,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                });
                for (m, data) in pa.levels.iter().enumerate() {
                    let s = pps >> m;
                    queue.write_texture(
                        wgpu::TexelCopyTextureInfo { texture: &ptex, mip_level: m as u32, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                        data,
                        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * s), rows_per_image: Some(s) },
                        wgpu::Extent3d { width: s, height: s, depth_or_array_layers: pa.pages * 2 },
                    );
                }
                println!("pbr atlas: {} pages, {} mips", pa.pages, pa.mips);
                (ptex, pa.pages, true)
            }
            None => {
                let ptex = device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("atlas_pbr_fallback"),
                    size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 2 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                });
                // Layer 0: neutral OpenGL tangent normal (128,128,255) + AO (255)
                // Layer 1: neutral ORM (AO=255, roughness=230 (~0.9), metallic=0, A=255)
                let fallback: [u8; 8] = [128, 128, 255, 255, 255, 230, 0, 255];
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo { texture: &ptex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                    &fallback,
                    wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: Some(1) },
                    wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 2 },
                );
                (ptex, 0, false)
            }
        };
        let pbr_view = pbr_tex.create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::D2Array), ..Default::default() });

        let mats: Vec<[f32; 8]> =
            cache.materials.iter().map(|m| [m.kind as f32, m.emit, if m.emit > 0.0 { 1.0 } else { 0.0 }, 0.0, m.color[0], m.color[1], m.color[2], 1.0]).collect();
        let mat_buf =
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("materials"), contents: bytemuck::cast_slice(&mats), usage: wgpu::BufferUsages::STORAGE });
        let globals = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals"),
            size: std::mem::size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let entry = |binding: u32, visibility: wgpu::ShaderStages, ty: wgpu::BindingType| wgpu::BindGroupLayoutEntry { binding, visibility, ty, count: None };
        let bgl0 = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                entry(
                    0,
                    wgpu::ShaderStages::VERTEX_FRAGMENT,
                    wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                ),
                entry(
                    1,
                    wgpu::ShaderStages::FRAGMENT,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                ),
                entry(
                    2,
                    wgpu::ShaderStages::FRAGMENT,
                    wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None },
                ),
                entry(
                    3,
                    wgpu::ShaderStages::FRAGMENT,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                ),
            ],
        });
        let bgl1 = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                entry(
                    20,
                    wgpu::ShaderStages::VERTEX_FRAGMENT,
                    wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Depth, view_dimension: wgpu::TextureViewDimension::D2Array, multisampled: false },
                ),
                entry(21, wgpu::ShaderStages::VERTEX_FRAGMENT, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison)),
            ],
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &bgl0,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: globals.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&tex_view) },
                wgpu::BindGroupEntry { binding: 2, resource: mat_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&pbr_view) },
            ],
        });
        // shadow maps: one 2D array, one layer per cascade
        let stex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("shadow"),
            size: wgpu::Extent3d { width: SHADOW_SIZE, height: SHADOW_SIZE, depth_or_array_layers: CASCADES as u32 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let shadow_layers = (0..CASCADES as u32)
            .map(|i| {
                stex.create_view(&wgpu::TextureViewDescriptor {
                    dimension: Some(wgpu::TextureViewDimension::D2),
                    base_array_layer: i,
                    array_layer_count: Some(1),
                    ..Default::default()
                })
            })
            .collect();
        let shadow_all = stex.create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::D2Array), ..Default::default() });
        let cmp = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });
        let bind_shadow = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &bgl1,
            entries: &[
                wgpu::BindGroupEntry { binding: 20, resource: wgpu::BindingResource::TextureView(&shadow_all) },
                wgpu::BindGroupEntry { binding: 21, resource: wgpu::BindingResource::Sampler(&cmp) },
            ],
        });

        let common = include_str!("common.wgsl");
        let shadow_src = include_str!("shadow.wgsl");
        let geo_src = format!("{common}\n{}\n{shadow_src}", include_str!("shader.wgsl"));
        let post_src = format!("{common}\n{}\n{shadow_src}", include_str!("post.wgsl"));
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("shader"), source: wgpu::ShaderSource::Wgsl(geo_src.into()) });
        let post_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("post"), source: wgpu::ShaderSource::Wgsl(post_src.into()) });
        let pc = [wgpu::PushConstantRange { stages: wgpu::ShaderStages::VERTEX_FRAGMENT, range: 0..32 }];
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[&bgl0, &bgl1], push_constant_ranges: &pc });
        let layout_shadow = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[&bgl0], push_constant_ranges: &pc });
        let attrs = wgpu::vertex_attr_array![0 => Uint16x4, 1 => Snorm8x4, 2 => Float32x2];
        let vlayout = wgpu::VertexBufferLayout { array_stride: VERTEX_BYTES, step_mode: wgpu::VertexStepMode::Vertex, attributes: &attrs };
        let rev_depth = |write: bool| {
            Some(wgpu::DepthStencilState {
                format: DEPTH,
                depth_write_enabled: write,
                depth_compare: wgpu::CompareFunction::GreaterEqual,
                stencil: Default::default(),
                bias: Default::default(),
            })
        };
        let hdr_t = |blend: Option<wgpu::BlendState>| Some(wgpu::ColorTargetState { format: HDR, blend, write_mask: wgpu::ColorWrites::ALL });
        let opaque = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("opaque"),
            layout: Some(&layout),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs"), buffers: std::slice::from_ref(&vlayout), compilation_options: Default::default() },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_opaque"),
                targets: &[
                    Some(wgpu::ColorTargetState { format: ALBEDO, blend: None, write_mask: wgpu::ColorWrites::ALL }),
                    Some(wgpu::ColorTargetState { format: NORMAL, blend: None, write_mask: wgpu::ColorWrites::ALL }),
                    hdr_t(None),
                    Some(wgpu::ColorTargetState { format: ORM, blend: None, write_mask: wgpu::ColorWrites::ALL }),
                ],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState { cull_mode: Some(wgpu::Face::Back), ..Default::default() },
            depth_stencil: rev_depth(true),
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        let add = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::One, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Add };
        let reveal_blend = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::Zero, dst_factor: wgpu::BlendFactor::OneMinusSrc, operation: wgpu::BlendOperation::Add };
        let trans = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("trans"),
            layout: Some(&layout),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs"), buffers: std::slice::from_ref(&vlayout), compilation_options: Default::default() },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_trans"),
                targets: &[
                    hdr_t(Some(wgpu::BlendState { color: add, alpha: add })),
                    Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::R16Float,
                        blend: Some(wgpu::BlendState { color: reveal_blend, alpha: reveal_blend }),
                        write_mask: wgpu::ColorWrites::ALL,
                    }),
                ],
                compilation_options: Default::default(),
            }),
            primitive: Default::default(),
            depth_stencil: rev_depth(false),
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        let shadow = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("shadow"),
            layout: Some(&layout_shadow),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_shadow"), buffers: std::slice::from_ref(&vlayout), compilation_options: Default::default() },
            fragment: Some(wgpu::FragmentState { module: &shader, entry_point: Some("fs_shadow"), targets: &[], compilation_options: Default::default() }),
            primitive: Default::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH,
                depth_write_enabled: true,
                depth_compare: wgpu::CompareFunction::Less,
                stencil: Default::default(),
                bias: wgpu::DepthBiasState { constant: 2, slope_scale: 2.0, clamp: 0.0 },
            }),
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        // splats: one instance per splat, 4-vertex strip
        let sattrs = wgpu::vertex_attr_array![0 => Float32x3, 1 => Snorm16x4, 2 => Float32x3, 3 => Unorm8x4, 4 => Unorm8x4, 5 => Unorm8x4];
        let slayout = wgpu::VertexBufferLayout { array_stride: SPLAT_BYTES, step_mode: wgpu::VertexStepMode::Instance, attributes: &sattrs };
        let strip = wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() };
        let splat = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("splat"),
            layout: Some(&layout),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_splat"), buffers: std::slice::from_ref(&slayout), compilation_options: Default::default() },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_splat"),
                targets: &[
                    hdr_t(Some(wgpu::BlendState { color: add, alpha: add })),
                    Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::R16Float,
                        blend: Some(wgpu::BlendState { color: reveal_blend, alpha: reveal_blend }),
                        write_mask: wgpu::ColorWrites::ALL,
                    }),
                ],
                compilation_options: Default::default(),
            }),
            primitive: strip,
            depth_stencil: rev_depth(false),
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        let splat_shadow = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("splat shadow"),
            layout: Some(&layout_shadow),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_splat_shadow"), buffers: &[slayout], compilation_options: Default::default() },
            fragment: Some(wgpu::FragmentState { module: &shader, entry_point: Some("fs_splat_shadow"), targets: &[], compilation_options: Default::default() }),
            primitive: strip,
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH,
                depth_write_enabled: true,
                depth_compare: wgpu::CompareFunction::Less,
                stencil: Default::default(),
                bias: wgpu::DepthBiasState { constant: 2, slope_scale: 2.0, clamp: 0.0 },
            }),
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        let olayout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[], push_constant_ranges: &[] });
        let oattrs = wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x4];
        let overlay = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("overlay"),
            layout: Some(&olayout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_overlay"),
                buffers: &[wgpu::VertexBufferLayout { array_stride: 24, step_mode: wgpu::VertexStepMode::Vertex, attributes: &oattrs }],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_overlay"),
                targets: &[Some(wgpu::ColorTargetState { format, blend: Some(wgpu::BlendState::ALPHA_BLENDING), write_mask: wgpu::ColorWrites::ALL })],
                compilation_options: Default::default(),
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        let r8 = wgpu::TextureFormat::R8Unorm;
        let post = Post {
            ssao: full_pipeline(&device, &post_mod, "fs_ssao", r8, None),
            blur: full_pipeline(&device, &post_mod, "fs_ao_blur", r8, None),
            composite: full_pipeline(&device, &post_mod, "fs_composite", HDR, None),
            resolve: full_pipeline(&device, &post_mod, "fs_oit_resolve", HDR, Some(wgpu::BlendState::ALPHA_BLENDING)),
            down: full_pipeline(&device, &post_mod, "fs_bloom_down", HDR, None),
            up: full_pipeline(&device, &post_mod, "fs_bloom_up", HDR, Some(wgpu::BlendState { color: add, alpha: add })),
            tonemap: full_pipeline(&device, &post_mod, "fs_tonemap", format, None),
            shadow_all,
            cmp,
            lin: device.create_sampler(&wgpu::SamplerDescriptor {
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                address_mode_u: wgpu::AddressMode::ClampToEdge,
                address_mode_v: wgpu::AddressMode::ClampToEdge,
                ..Default::default()
            }),
        };
        let index = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("quad indices"),
            contents: bytemuck::cast_slice(&quad_indices(cache.max_quads.max(1))),
            usage: wgpu::BufferUsages::INDEX,
        });
        let overlay_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("overlay"),
            size: 24 * 6 * 512,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let timer = Timer::new(&device, &queue, ts);
        println!("GPU timestamps: {ts}");
        let t = Targets::new(&device, &post, &globals, config.width, config.height);
        Ok(Gpu {
            window,
            surface,
            device: Arc::new(device),
            queue,
            config,
            opaque,
            trans,
            shadow,
            splat,
            splat_shadow,
            overlay,
            bind,
            bind_shadow,
            globals,
            index,
            overlay_buf,
            shadow_layers,
            pages: atlas.pages,
            pbr_pages,
            has_pbr,
            copy_src,
            timer,
            post,
            t,
        })
    }

    pub fn resize(&mut self, w: u32, h: u32) {
        if w == 0 || h == 0 {
            return;
        }
        self.config.width = w;
        self.config.height = h;
        self.surface.configure(&self.device, &self.config);
        self.t = Targets::new(&self.device, &self.post, &self.globals, w, h);
    }

    /// Fullscreen pass helper.
    pub fn full_pass(
        &self,
        enc: &mut wgpu::CommandEncoder,
        label: &str,
        target: &wgpu::TextureView,
        clear: Option<wgpu::Color>,
        p: &wgpu::RenderPipeline,
        bgs: &[wgpu::BindGroup; 2],
        ts: Option<wgpu::RenderPassTimestampWrites>,
    ) {
        let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(label),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                resolve_target: None,
                ops: wgpu::Operations { load: clear.map(wgpu::LoadOp::Clear).unwrap_or(wgpu::LoadOp::Load), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: ts,
            occlusion_query_set: None,
        });
        rp.set_pipeline(p);
        rp.set_bind_group(0, &bgs[0], &[]);
        rp.set_bind_group(1, &bgs[1], &[]);
        rp.draw(0..3, 0..1);
    }
}
