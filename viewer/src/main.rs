//! Dürer viewer: real-time rasterised viewer for Dürer viewer caches (`duerer export --viewer-cache`).
//!
//! usage: viewer <cache dir> [--px 4] [--mem-mb 8192] [--upload-mb 64] [--threads 6]
//!               [--size 1600x900] [--vsync off] [--bench low|high|turn|horizon|all [--bench-out f.json] [--bench-center x,z]]
//!               [--pos x,y,z] [--look yaw,pitch] [--screenshot out.png [--after 5]] [--lod-tint]
//!
//! Controls (Minecraft creative flight): click into the window to capture the mouse, mouse look,
//! WASD move horizontally, Space up, Shift down, Ctrl or double-tap W sprint, mouse wheel fly speed,
//! F1 hide HUD, F2 screenshot (<cache>/screenshots/), F3 tint by LOD level, Esc release mouse
//! (Esc again or Cmd+Q quit), V toggle vsync, P print camera.

mod cache;

use anyhow::{Context, Result};
use cache::{cell_size, quant_scale, Cache, Loader};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use wgpu::util::DeviceExt;
use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{CursorGrabMode, Window, WindowId};

// ---------------------------------------------------------------- small math (column-major)

type M4 = [[f32; 4]; 4];

fn mul(a: &M4, b: &M4) -> M4 {
    let mut r = [[0.0; 4]; 4];
    for (j, col) in r.iter_mut().enumerate() {
        for (i, v) in col.iter_mut().enumerate() {
            *v = (0..4).map(|k| a[k][i] * b[j][k]).sum();
        }
    }
    r
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

// ---------------------------------------------------------------- options

#[derive(Clone)]
struct Args {
    dir: PathBuf,
    px: f32,
    mem_mb: u64,
    upload_mb: u64,
    threads: usize,
    size: (u32, u32),
    vsync: bool,
    bench: Option<String>,
    bench_out: Option<PathBuf>,
    pos: Option<[f32; 3]>,
    look: Option<(f32, f32)>,
    screenshot: Option<PathBuf>,
    after: f32,
    fov: f32,
    lod_tint: bool,
    bench_center: Option<(f32, f32)>,
}

fn parse_args() -> Result<Args> {
    let mut a = Args { dir: PathBuf::new(), px: 4.0, mem_mb: 8192, upload_mb: 64, threads: 6, size: (1600, 900), vsync: true, bench: None, bench_out: None, pos: None, look: None, screenshot: None, after: 5.0, fov: 70.0, lod_tint: false, bench_center: None };
    let mut it = std::env::args().skip(1);
    let mut dir = None;
    let floats = |s: &str| -> Result<Vec<f32>> { s.split(',').map(|v| v.trim().parse::<f32>().map_err(Into::into)).collect() };
    while let Some(s) = it.next() {
        let mut val = || it.next().with_context(|| format!("{s} needs a value"));
        match s.as_str() {
            "--px" => a.px = val()?.parse()?,
            "--mem-mb" => a.mem_mb = val()?.parse()?,
            "--upload-mb" => a.upload_mb = val()?.parse()?,
            "--threads" => a.threads = val()?.parse()?,
            "--fov" => a.fov = val()?.parse()?,
            "--size" => {
                let v = val()?;
                let (w, h) = v.split_once('x').context("--size WxH")?;
                a.size = (w.parse()?, h.parse()?);
            }
            "--vsync" => a.vsync = val()? != "off",
            "--bench" => a.bench = Some(val()?),
            "--bench-out" => a.bench_out = Some(val()?.into()),
            "--pos" => {
                let v = floats(&val()?)?;
                a.pos = Some([v[0], v[1], v[2]]);
            }
            "--look" => {
                let v = floats(&val()?)?;
                a.look = Some((v[0], v[1]));
            }
            "--screenshot" => a.screenshot = Some(val()?.into()),
            "--after" => a.after = val()?.parse()?,
            "--lod-tint" => a.lod_tint = true,
            "--bench-center" => {
                let v = floats(&val()?)?;
                a.bench_center = Some((v[0], v[1]));
            }
            "-h" | "--help" => {
                println!("{}", include_str!("main.rs").lines().take(9).map(|l| l.trim_start_matches("//!").trim_start_matches(' ')).collect::<Vec<_>>().join("\n"));
                std::process::exit(0);
            }
            _ if !s.starts_with("--") && dir.is_none() => dir = Some(PathBuf::from(&s)),
            _ => anyhow::bail!("unknown argument {s}"),
        }
    }
    a.dir = dir.context("usage: viewer <cache dir> [options]")?;
    if a.bench.is_some() {
        a.vsync = false;
    }
    Ok(a)
}

// ---------------------------------------------------------------- camera

/// Minecraft creative flight speed (blocks/s); sprint doubles it, the mouse wheel scales it.
const FLY_SPEED: f32 = 10.9;
const VERTICAL_RATIO: f32 = 0.7;
const GLIDE_H: f32 = 0.2;
const GLIDE_V: f32 = 0.08;
const SPRINT_FOV: f32 = 1.1;
const DOUBLE_TAP: f32 = 0.3;

struct Camera {
    pos: [f32; 3],
    yaw: f32,
    pitch: f32,
    speed: f32,
    vel: [f32; 3],
}

impl Camera {
    fn forward(&self) -> [f32; 3] {
        [self.pitch.cos() * self.yaw.sin(), self.pitch.sin(), -self.pitch.cos() * self.yaw.cos()]
    }
    /// forward on the ground plane (Minecraft: W does not climb when looking up)
    fn flat_forward(&self) -> [f32; 3] {
        [self.yaw.sin(), 0.0, -self.yaw.cos()]
    }
    fn right(&self) -> [f32; 3] {
        [self.yaw.cos(), 0.0, self.yaw.sin()]
    }
    /// camera-relative view-projection (reverse-Z, infinite far plane)
    fn viewproj(&self, aspect: f32, fov_deg: f32) -> M4 {
        let f = self.forward();
        let r = self.right();
        let u = [r[1] * f[2] - r[2] * f[1], r[2] * f[0] - r[0] * f[2], r[0] * f[1] - r[1] * f[0]];
        let view: M4 = [[r[0], u[0], -f[0], 0.0], [r[1], u[1], -f[1], 0.0], [r[2], u[2], -f[2], 0.0], [0.0, 0.0, 0.0, 1.0]];
        let t = 1.0 / (fov_deg.to_radians() / 2.0).tan();
        let near = 0.1;
        let proj: M4 = [[t / aspect, 0.0, 0.0, 0.0], [0.0, t, 0.0, 0.0], [0.0, 0.0, 0.0, -1.0], [0.0, 0.0, near, 0.0]];
        mul(&proj, &view)
    }
}

fn frustum_planes(vp: &M4) -> [[f32; 4]; 5] {
    let row = |i: usize| [vp[0][i], vp[1][i], vp[2][i], vp[3][i]];
    let (r0, r1, r2, r3) = (row(0), row(1), row(2), row(3));
    let add = |a: [f32; 4], b: [f32; 4], s: f32| [a[0] + s * b[0], a[1] + s * b[1], a[2] + s * b[2], a[3] + s * b[3]];
    [add(r3, r0, 1.0), add(r3, r0, -1.0), add(r3, r1, 1.0), add(r3, r1, -1.0), add(r3, r2, -1.0)]
}

fn box_visible(planes: &[[f32; 4]; 5], lo: [f32; 3], hi: [f32; 3]) -> bool {
    planes.iter().all(|p| {
        let x = if p[0] > 0.0 { hi[0] } else { lo[0] };
        let y = if p[1] > 0.0 { hi[1] } else { lo[1] };
        let z = if p[2] > 0.0 { hi[2] } else { lo[2] };
        p[0] * x + p[1] * y + p[2] * z + p[3] >= 0.0
    })
}

fn box_distance(lo: [f32; 3], hi: [f32; 3]) -> f32 {
    // camera at the origin (boxes are camera-relative)
    let mut d2 = 0.0;
    for i in 0..3 {
        let v = if 0.0 < lo[i] {
            lo[i]
        } else if 0.0 > hi[i] {
            -hi[i]
        } else {
            0.0
        };
        d2 += v * v;
    }
    d2.sqrt()
}

// ---------------------------------------------------------------- GPU state

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Globals {
    viewproj: M4,
    sun: [f32; 4],
    fog: [f32; 4],
    params: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Push {
    origin: [f32; 4],
    info: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct OVert {
    p: [f32; 2],
    c: [f32; 4],
}

const VERTEX_BYTES: u64 = 20;
const FOG_RGB: [f32; 3] = [0.62, 0.75, 0.93];

struct Gpu {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    device: Arc<wgpu::Device>,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    depth: wgpu::TextureView,
    opaque: wgpu::RenderPipeline,
    trans: wgpu::RenderPipeline,
    overlay: wgpu::RenderPipeline,
    bind: wgpu::BindGroup,
    globals: wgpu::Buffer,
    index: wgpu::Buffer,
    overlay_buf: wgpu::Buffer,
    pages: u32,
    copy_src: bool,
    timer: Timer,
}

/// GPU time of the scene pass via timestamp queries; slots are read back a few frames later.
struct Timer {
    slots: Vec<TimerSlot>,
    next: usize,
    period_ns: f32,
}

struct TimerSlot {
    qs: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    read: wgpu::Buffer,
    state: Arc<std::sync::atomic::AtomicU8>, // 0 free, 1 in flight, 2 mapped
}

impl Timer {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue, enabled: bool) -> Timer {
        let slots = if enabled {
            (0..4)
                .map(|_| TimerSlot {
                    qs: device.create_query_set(&wgpu::QuerySetDescriptor { label: None, ty: wgpu::QueryType::Timestamp, count: 2 }),
                    resolve: device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 16, usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC, mapped_at_creation: false }),
                    read: device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 16, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false }),
                    state: Arc::new(std::sync::atomic::AtomicU8::new(0)),
                })
                .collect()
        } else {
            Vec::new()
        };
        Timer { slots, next: 0, period_ns: queue.get_timestamp_period() }
    }
    fn collect(&mut self, device: &wgpu::Device) -> Option<f32> {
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
    fn take(&mut self) -> Option<usize> {
        let n = self.slots.len();
        (0..n).map(|i| (self.next + i) % n.max(1)).find(|&i| self.slots[i].state.load(std::sync::atomic::Ordering::Acquire) == 0).inspect(|&i| self.next = (i + 1) % n)
    }
}

fn depth_view(device: &wgpu::Device, w: u32, h: u32) -> wgpu::TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("depth"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .create_view(&Default::default())
}

fn quad_indices(quads: u32) -> Vec<u32> {
    let mut v = Vec::with_capacity(quads as usize * 6);
    for q in 0..quads {
        let b = q * 4;
        v.extend_from_slice(&[b, b + 1, b + 2, b, b + 2, b + 3]);
    }
    v
}

impl Gpu {
    fn new(window: Arc<Window>, cache: &Cache, args: &Args) -> Result<Gpu> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor { backends: wgpu::Backends::PRIMARY, ..Default::default() });
        let surface = instance.create_surface(window.clone())?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions { power_preference: wgpu::PowerPreference::HighPerformance, compatible_surface: Some(&surface), force_fallback_adapter: false })).context("no GPU adapter")?;
        println!("adapter: {:?}", adapter.get_info());
        let limits = wgpu::Limits { max_push_constant_size: 32, ..adapter.limits() };
        let ts = adapter.features().contains(wgpu::Features::TIMESTAMP_QUERY);
        let feats = wgpu::Features::PUSH_CONSTANTS | if ts { wgpu::Features::TIMESTAMP_QUERY } else { wgpu::Features::empty() };
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { label: None, required_features: feats, required_limits: limits, memory_hints: wgpu::MemoryHints::Performance }, None))?;
        let size = window.inner_size();
        let caps = surface.get_capabilities(&adapter);
        let format = caps.formats.iter().copied().find(|f| f.is_srgb()).unwrap_or(caps.formats[0]);
        let copy_src = caps.usages.contains(wgpu::TextureUsages::COPY_SRC);
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | if copy_src { wgpu::TextureUsages::COPY_SRC } else { wgpu::TextureUsages::empty() },
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: if args.vsync { wgpu::PresentMode::AutoVsync } else { wgpu::PresentMode::AutoNoVsync },
            desired_maximum_frame_latency: 2,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
        };
        surface.configure(&device, &config);
        let depth = depth_view(&device, config.width, config.height);

        // atlas
        let t = Instant::now();
        let atlas = cache::read_atlas(&args.dir)?;
        let ps = atlas.tile * atlas.per_row;
        let tex = device.create_texture(&wgpu::TextureDescriptor {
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
                wgpu::ImageCopyTexture { texture: &tex, mip_level: m as u32, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                data,
                wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(4 * s), rows_per_image: Some(s) },
                wgpu::Extent3d { width: s, height: s, depth_or_array_layers: atlas.pages * 2 },
            );
        }
        let tex_view = tex.create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::D2Array), ..Default::default() });
        println!("atlas: {} materials, {} pages, {:.0} ms", cache.materials.len(), atlas.pages, t.elapsed().as_secs_f64() * 1e3);

        let mats: Vec<[f32; 8]> = cache.materials.iter().map(|m| [m.kind as f32, m.emit, if m.emit > 0.0 { 1.0 } else { 0.0 }, 0.0, m.color[0], m.color[1], m.color[2], 1.0]).collect();
        let mat_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("materials"), contents: bytemuck::cast_slice(&mats), usage: wgpu::BufferUsages::STORAGE });
        let globals = device.create_buffer(&wgpu::BufferDescriptor { label: Some("globals"), size: std::mem::size_of::<Globals>() as u64, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::VERTEX_FRAGMENT, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2Array, multisampled: false }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 2, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None }, count: None },
            ],
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: globals.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&tex_view) },
                wgpu::BindGroupEntry { binding: 2, resource: mat_buf.as_entire_binding() },
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[&bgl], push_constant_ranges: &[wgpu::PushConstantRange { stages: wgpu::ShaderStages::VERTEX_FRAGMENT, range: 0..32 }] });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("shader"), source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()) });
        let attrs = wgpu::vertex_attr_array![0 => Uint16x4, 1 => Snorm8x4, 2 => Float32x2];
        let vlayout = wgpu::VertexBufferLayout { array_stride: VERTEX_BYTES, step_mode: wgpu::VertexStepMode::Vertex, attributes: &attrs };
        let mk = |fs: &str, blend: Option<wgpu::BlendState>, write: bool| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(fs),
                layout: Some(&layout),
                vertex: wgpu::VertexState { module: &shader, entry_point: "vs", buffers: &[vlayout.clone()], compilation_options: Default::default() },
                fragment: Some(wgpu::FragmentState { module: &shader, entry_point: fs, targets: &[Some(wgpu::ColorTargetState { format, blend, write_mask: wgpu::ColorWrites::ALL })], compilation_options: Default::default() }),
                primitive: wgpu::PrimitiveState { cull_mode: if fs == "fs_opaque" { Some(wgpu::Face::Back) } else { None }, ..Default::default() },
                depth_stencil: Some(wgpu::DepthStencilState { format: wgpu::TextureFormat::Depth32Float, depth_write_enabled: write, depth_compare: wgpu::CompareFunction::GreaterEqual, stencil: Default::default(), bias: Default::default() }),
                multisample: Default::default(),
                multiview: None,
                cache: None,
            })
        };
        let opaque = mk("fs_opaque", None, true);
        let trans = mk("fs_trans", Some(wgpu::BlendState::ALPHA_BLENDING), false);
        let olayout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[], push_constant_ranges: &[] });
        let oattrs = wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x4];
        let overlay = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("overlay"),
            layout: Some(&olayout),
            vertex: wgpu::VertexState { module: &shader, entry_point: "vs_overlay", buffers: &[wgpu::VertexBufferLayout { array_stride: 24, step_mode: wgpu::VertexStepMode::Vertex, attributes: &oattrs }], compilation_options: Default::default() },
            fragment: Some(wgpu::FragmentState { module: &shader, entry_point: "fs_overlay", targets: &[Some(wgpu::ColorTargetState { format, blend: Some(wgpu::BlendState::ALPHA_BLENDING), write_mask: wgpu::ColorWrites::ALL })], compilation_options: Default::default() }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        let index = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("quad indices"), contents: bytemuck::cast_slice(&quad_indices(cache.max_quads.max(1))), usage: wgpu::BufferUsages::INDEX });
        let overlay_buf = device.create_buffer(&wgpu::BufferDescriptor { label: Some("overlay"), size: 24 * 6 * 512, usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let timer = Timer::new(&device, &queue, ts);
        println!("GPU timestamps: {ts}");
        Ok(Gpu { window, surface, device: Arc::new(device), queue, config, depth, opaque, trans, overlay, bind, globals, index, overlay_buf, pages: atlas.pages, copy_src, timer })
    }

    fn resize(&mut self, w: u32, h: u32) {
        if w == 0 || h == 0 {
            return;
        }
        self.config.width = w;
        self.config.height = h;
        self.surface.configure(&self.device, &self.config);
        self.depth = depth_view(&self.device, w, h);
    }
}

// ---------------------------------------------------------------- streaming state

struct Resident {
    buf: wgpu::Buffer,
    bytes: u64,
}

#[derive(Default, Clone, Copy)]
struct FrameStats {
    dt_ms: f32,
    gpu_ms: f32,
    acquire_ms: f32,
    cpu_ms: f32,
    draws: u32,
    quads: u64,
    uploaded_mb: f32,
    upload_ms: f32,
    pending: u32,
    resident_mb: f32,
    level_mix: [u32; 9],
}

struct Bench {
    name: String,
    segments: Vec<(String, f32)>,
    start: Instant,
    frames: Vec<(String, FrameStats)>,
    last_seg: String,
}

struct State {
    args: Args,
    cache: Arc<Cache>,
    loader: Loader,
    gpu: Gpu,
    cam: Camera,
    resident: Vec<Option<Resident>>,
    last_used: Vec<u64>,
    split: Vec<bool>,
    ready: VecDeque<(u32, cache::Loaded)>,
    queued: Vec<bool>,
    resident_bytes: u64,
    frame: u64,
    last: Instant,
    keys: std::collections::HashSet<KeyCode>,
    looking: bool,
    grabbed: bool,
    sprint: bool,
    last_w: Option<Instant>,
    hud: bool,
    shot_req: bool,
    fov_now: f32,
    debug: bool,
    history: VecDeque<f32>,
    title_at: Instant,
    started: Instant,
    bench: Option<Bench>,
    shot_done: bool,
    stats: FrameStats,
}

impl State {
    fn new(window: Arc<Window>, args: Args) -> Result<State> {
        let t = Instant::now();
        let cache = Arc::new(Cache::open(&args.dir)?);
        println!("cache: {} nodes, {} roots (level {}), {} materials, max quads/node {}, open {:.0} ms\n  {}", cache.nodes.len(), cache.roots.len(), cache.max_level, cache.materials.len(), cache.max_quads, t.elapsed().as_secs_f64() * 1e3, cache.info);
        let gpu = Gpu::new(window, &cache, &args)?;
        let n = cache.nodes.len();
        let (lo, hi) = cache.extent;
        let center = [(lo[0] + hi[0]) / 2.0, 160.0, (lo[2] + hi[2]) / 2.0];
        let mut cam = Camera { pos: args.pos.unwrap_or(center), yaw: 0.0, pitch: -0.35, speed: FLY_SPEED, vel: [0.0; 3] };
        if let Some((y, p)) = args.look {
            cam.yaw = y.to_radians();
            cam.pitch = p.to_radians();
        }
        let mut s = State {
            loader: Loader::new(cache.clone(), gpu.device.clone(), args.threads),
            cache,
            gpu,
            cam,
            resident: (0..n).map(|_| None).collect(),
            last_used: vec![0; n],
            split: vec![false; n],
            ready: VecDeque::new(),
            queued: vec![false; n],
            resident_bytes: 0,
            frame: 0,
            last: Instant::now(),
            keys: Default::default(),
            looking: false,
            grabbed: false,
            sprint: false,
            last_w: None,
            hud: true,
            shot_req: false,
            fov_now: args.fov,
            debug: args.lod_tint,
            history: VecDeque::new(),
            title_at: Instant::now(),
            started: Instant::now(),
            bench: None,
            shot_done: false,
            stats: FrameStats::default(),
            args,
        };
        // roots: loaded up front (they guarantee that something is always drawable)
        let t = Instant::now();
        for r in s.cache.roots.clone() {
            let data = s.cache.read(r)?;
            s.upload(r, &data);
        }
        println!("roots loaded: {:.1} MB in {:.0} ms", s.resident_bytes as f64 / 1e6, t.elapsed().as_secs_f64() * 1e3);
        if let Some(b) = s.args.bench.clone() {
            let all = [("low", 20.0), ("high", 15.0), ("turn", 8.0), ("horizon", 12.0)];
            let segments: Vec<(String, f32)> = all.iter().filter(|(n, _)| b == "all" || b == *n).map(|(n, d)| (n.to_string(), *d)).collect();
            anyhow::ensure!(!segments.is_empty(), "--bench low|high|turn|horizon|all");
            s.bench = Some(Bench { name: b, segments, start: Instant::now(), frames: Vec::new(), last_seg: String::new() });
        }
        s.started = Instant::now();
        s.last = Instant::now();
        Ok(s)
    }

    fn upload(&mut self, id: u32, data: &[u8]) {
        let l = cache::make_buffer(&self.gpu.device, data);
        self.insert(id, l);
    }

    fn insert(&mut self, id: u32, l: cache::Loaded) {
        if self.resident[id as usize].is_some() {
            return;
        }
        // empty node: tiny placeholder so residency is uniform
        let buf = l.buf.unwrap_or_else(|| self.gpu.device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 4, usage: wgpu::BufferUsages::VERTEX, mapped_at_creation: false }));
        self.resident_bytes += l.bytes;
        self.resident[id as usize] = Some(Resident { buf, bytes: l.bytes });
        self.last_used[id as usize] = self.frame;
    }

    fn is_ready(&self, id: u32) -> bool {
        self.resident[id as usize].is_some() || self.cache.nodes[id as usize].blob.is_none()
    }

    /// Bench camera path; returns false when finished.
    fn bench_camera(&mut self) -> bool {
        let Some(b) = &self.bench else { return true };
        let (lo, hi) = self.cache.extent;
        let mut t = b.start.elapsed().as_secs_f32();
        let mut seg = None;
        for (name, d) in &b.segments {
            if t < *d {
                seg = Some((name.clone(), t / d));
                break;
            }
            t -= d;
        }
        let Some((name, u)) = seg else { return false };
        let (cx, cz) = self.args.bench_center.unwrap_or(((lo[0] + hi[0]) / 2.0, (lo[2] + hi[2]) / 2.0));
        // half extents, capped to the 4096 test area so paths stay over terrain in big worlds
        let (ex, ez) = (((hi[0] - lo[0]) / 2.0).min(2048.0), ((hi[2] - lo[2]) / 2.0).min(2048.0));
        let c = &mut self.cam;
        match name.as_str() {
            // low flight along the diagonal, ~60 blocks/s over 20 s
            "low" => {
                let len = 1200.0f32.min(ex.min(ez) * 2.0 * 0.9);
                let d = std::f32::consts::FRAC_1_SQRT_2;
                let s = (u - 0.5) * len;
                c.pos = [cx + s * d, 120.0, cz + s * d];
                c.yaw = (135.0f32).to_radians();
                c.pitch = (-12.0f32).to_radians();
            }
            // high and fast across the whole area, ~250 blocks/s
            "high" => {
                let len = 3750.0f32.min(ex * 2.0 * 0.95);
                c.pos = [cx + (u - 0.5) * len, 320.0, cz - ez * 0.3];
                c.yaw = (90.0f32).to_radians();
                c.pitch = (-25.0f32).to_radians();
            }
            // far view: 700 blocks up, looking 8 degrees down, 400 blocks/s
            "horizon" => {
                let len = 4800.0f32.min(ez * 2.0 * 0.95);
                c.pos = [cx - ex * 0.2, 700.0, cz + (0.5 - u) * len];
                c.yaw = (20.0f32).to_radians();
                c.pitch = (-8.0f32).to_radians();
            }
            // full turn in place
            _ => {
                c.pos = [cx + ex * 0.3, 140.0, cz + ez * 0.3];
                c.yaw = u * std::f32::consts::TAU;
                c.pitch = (-15.0f32).to_radians();
            }
        }
        if let Some(b) = &mut self.bench {
            if self.frame > 2 {
                b.frames.push((b.last_seg.clone(), self.stats));
            }
            b.last_seg = name;
        }
        true
    }

    /// Minecraft creative flight: horizontal WASD (normalised), Space/Shift vertical, sprint x2,
    /// velocity eases towards the target (glide), FOV widens while sprinting.
    fn move_camera(&mut self, dt: f32) {
        let k = |c: KeyCode| self.keys.contains(&c);
        let f = self.cam.flat_forward();
        let r = self.cam.right();
        let (mut fx, mut fz) = (0.0f32, 0.0f32);
        if k(KeyCode::KeyW) {
            fz += 1.0;
        }
        if k(KeyCode::KeyS) {
            fz -= 1.0;
        }
        if k(KeyCode::KeyD) {
            fx += 1.0;
        }
        if k(KeyCode::KeyA) {
            fx -= 1.0;
        }
        let len = (fx * fx + fz * fz).sqrt().max(1.0);
        let (fx, fz) = (fx / len, fz / len);
        let mut up = 0.0f32;
        if k(KeyCode::Space) {
            up += 1.0;
        }
        if k(KeyCode::ShiftLeft) || k(KeyCode::ShiftRight) {
            up -= 1.0;
        }
        if !k(KeyCode::KeyW) {
            self.sprint = false;
        }
        let sprinting = self.sprint && k(KeyCode::KeyW);
        let hs = self.cam.speed * if sprinting { 2.0 } else { 1.0 };
        let vs = self.cam.speed * VERTICAL_RATIO;
        let target = [(f[0] * fz + r[0] * fx) * hs, up * vs, (f[2] * fz + r[2] * fx) * hs];
        let ah = 1.0 - (-dt / GLIDE_H).exp();
        let av = 1.0 - (-dt / GLIDE_V).exp();
        for i in 0..3 {
            let a = if i == 1 { av } else { ah };
            self.cam.vel[i] += (target[i] - self.cam.vel[i]) * a;
            if self.cam.vel[i].abs() < 1e-3 * self.cam.speed {
                self.cam.vel[i] = target[i];
            }
            self.cam.pos[i] += self.cam.vel[i] * dt;
        }
        let fov_target = self.args.fov * if sprinting { SPRINT_FOV } else { 1.0 };
        self.fov_now += (fov_target - self.fov_now) * (1.0 - (-dt / 0.08).exp());
    }

    fn frame(&mut self, el: &ActiveEventLoop) -> Result<()> {
        let now = Instant::now();
        let dt = now.duration_since(self.last).as_secs_f32();
        self.last = now;
        let t_cpu = Instant::now();
        // the interval that just ended belongs to the previous frame's work
        self.stats.dt_ms = dt * 1e3;
        self.history.push_back(self.stats.dt_ms);
        if self.history.len() > 240 {
            self.history.pop_front();
        }
        self.frame += 1;
        if self.bench.is_some() {
            if !self.bench_camera() {
                self.finish_bench()?;
                el.exit();
                return Ok(());
            }
        } else {
            self.move_camera(dt.min(0.1));
        }
        let gpu_prev = self.stats.gpu_ms;
        self.stats = FrameStats { gpu_ms: gpu_prev, ..Default::default() };
        // GPU time of an earlier frame (timestamp queries, read back without waiting)
        if let Some(ms) = self.gpu.timer.collect(&self.gpu.device) {
            self.stats.gpu_ms = ms;
        }

        // ---- receive decoded nodes, upload within the per-frame budget ----
        while let Ok((id, r)) = self.loader.rx.try_recv() {
            self.loader.done(id);
            match r {
                Ok(d) => {
                    // decoded, waiting for its upload slot: do not request it again
                    self.queued[id as usize] = true;
                    self.ready.push_back((id, d));
                }
                Err(e) => {
                    eprintln!("node {id}: {e:#}");
                    self.queued[id as usize] = false;
                }
            }
        }
        let t_up = Instant::now();
        let budget = self.args.upload_mb << 20;
        let mut up = 0u64;
        while up < budget {
            let Some((id, d)) = self.ready.pop_front() else { break };
            up += d.bytes;
            self.queued[id as usize] = false;
            self.insert(id, d);
        }
        self.stats.uploaded_mb = up as f32 / 1048576.0;
        self.stats.upload_ms = t_up.elapsed().as_secs_f32() * 1e3;

        // ---- LOD selection + culling ----
        let g = &self.gpu;
        let aspect = g.config.width as f32 / g.config.height as f32;
        let vp = self.cam.viewproj(aspect, self.fov_now);
        let planes = frustum_planes(&vp);
        let ppb_k = g.config.height as f32 / (2.0 * (self.fov_now.to_radians() / 2.0).tan());
        let thr = self.args.px;
        let cam = self.cam.pos;
        let mut draws: Vec<(f32, u32)> = Vec::new();
        let mut wanted: Vec<(f32, u32)> = Vec::new();
        let mut stack: Vec<u32> = self.cache.roots.clone();
        while let Some(id) = stack.pop() {
            let n = &self.cache.nodes[id as usize];
            let (lo, hi) = (sub(n.lo, cam), sub(n.hi, cam));
            if !box_visible(&planes, lo, hi) {
                continue;
            }
            self.last_used[id as usize] = self.frame;
            let d = box_distance(lo, hi).max(0.01);
            let px = cell_size(n.level) * ppb_k / d;
            let was = self.split[id as usize];
            let want = n.level > 0 && if was { px > thr * 0.8 } else { px > thr * 1.2 };
            self.split[id as usize] = want;
            if want {
                let ready = n.children.iter().all(|&c| self.is_ready(c));
                if ready {
                    stack.extend_from_slice(&n.children);
                    continue;
                }
                for &c in &n.children {
                    // children of a pending split count as used: loaded siblings must not be
                    // evicted while the others are still on their way
                    self.last_used[c as usize] = self.frame;
                    if !self.is_ready(c) && !self.queued[c as usize] {
                        wanted.push((px, c));
                    }
                }
            }
            if n.blob.is_some() {
                draws.push((d, id));
            }
        }
        // prefetch: the parents' siblings are not needed; request in priority order
        self.loader.request(wanted);

        // ---- eviction (LRU over nodes not visited for a while) ----
        if self.frame % 30 == 0 && self.resident_bytes > self.args.mem_mb << 20 {
            let mut cand: Vec<(u64, u32)> = (0..self.resident.len() as u32).filter(|&i| self.resident[i as usize].is_some() && self.cache.nodes[i as usize].level < self.cache.max_level && self.last_used[i as usize] + 60 < self.frame).map(|i| (self.last_used[i as usize], i)).collect();
            cand.sort();
            let target = (self.args.mem_mb << 20) * 9 / 10;
            for (_, i) in cand {
                if self.resident_bytes <= target {
                    break;
                }
                if let Some(r) = self.resident[i as usize].take() {
                    self.resident_bytes -= r.bytes;
                    r.buf.destroy();
                }
            }
        }

        // ---- render ----
        draws.sort_by(|a, b| a.0.total_cmp(&b.0));
        let globals = Globals {
            viewproj: vp,
            sun: { let s = [0.35f32, 0.85, 0.4]; let l = (s[0] * s[0] + s[1] * s[1] + s[2] * s[2]).sqrt(); [s[0] / l, s[1] / l, s[2] / l, 0.5] },
            fog: [FOG_RGB[0], FOG_RGB[1], FOG_RGB[2], 1.0 / 6000.0],
            params: [self.gpu.pages as f32, if self.debug { 1.0 } else { 0.0 }, 0.6, 0.25],
        };
        let tslot = self.gpu.timer.take();
        let g = &self.gpu;
        g.queue.write_buffer(&g.globals, 0, bytemuck::bytes_of(&globals));
        let t_acq = Instant::now();
        let frame = match g.surface.get_current_texture() {
            Ok(f) => f,
            Err(e) => {
                eprintln!("surface: {e}");
                g.surface.configure(&g.device, &g.config);
                return Ok(());
            }
        };
        self.stats.acquire_ms = t_acq.elapsed().as_secs_f32() * 1e3;
        let view = frame.texture.create_view(&Default::default());
        let mut enc = g.device.create_command_encoder(&Default::default());
        let push = |n: &cache::Node| -> Push {
            let s = cache::node_size(n.level);
            let o = [n.x as f32 * s - cam[0], self.cache.y_origin - cam[1], n.z as f32 * s - cam[2], 1.0 / quant_scale(n.level)];
            Push { origin: o, info: [n.level as f32, 0.0, 0.0, 0.0] }
        };
        {
            let sky = [FOG_RGB[0] as f64, FOG_RGB[1] as f64, FOG_RGB[2] as f64];
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("scene"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &view, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color { r: sky[0], g: sky[1], b: sky[2], a: 1.0 }), store: wgpu::StoreOp::Store } })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment { view: &g.depth, depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0.0), store: wgpu::StoreOp::Discard }), stencil_ops: None }),
                timestamp_writes: tslot.map(|i| wgpu::RenderPassTimestampWrites { query_set: &g.timer.slots[i].qs, beginning_of_pass_write_index: Some(0), end_of_pass_write_index: Some(1) }),
                occlusion_query_set: None,
            });
            rp.set_bind_group(0, &g.bind, &[]);
            rp.set_index_buffer(g.index.slice(..), wgpu::IndexFormat::Uint32);
            rp.set_pipeline(&g.opaque);
            for &(_, id) in &draws {
                let n = &self.cache.nodes[id as usize];
                let Some(r) = &self.resident[id as usize] else { continue };
                self.stats.level_mix[n.level as usize] += 1;
                if n.qo == 0 {
                    continue;
                }
                rp.set_push_constants(wgpu::ShaderStages::VERTEX_FRAGMENT, 0, bytemuck::bytes_of(&push(n)));
                rp.set_vertex_buffer(0, r.buf.slice(..));
                rp.draw_indexed(0..n.qo * 6, 0, 0..1);
                self.stats.draws += 1;
                self.stats.quads += n.qo as u64;
            }
            rp.set_pipeline(&g.trans);
            for &(_, id) in draws.iter().rev() {
                let n = &self.cache.nodes[id as usize];
                let Some(r) = &self.resident[id as usize] else { continue };
                if n.qt == 0 {
                    continue;
                }
                rp.set_push_constants(wgpu::ShaderStages::VERTEX_FRAGMENT, 0, bytemuck::bytes_of(&push(n)));
                rp.set_vertex_buffer(0, r.buf.slice(..));
                rp.draw_indexed(0..n.qt * 6, (n.qo * 4) as i32, 0..1);
                self.stats.draws += 1;
                self.stats.quads += n.qt as u64;
            }
        }
        // overlay: frame-time graph, 1 bar per frame, lines at 16.7 / 33.3 ms (F1 hides it)
        if self.hud {
            let (w, h) = (g.config.width as f32, g.config.height as f32);
            let sc = g.window.scale_factor() as f32;
            let (gx, gy, gw, gh) = (10.0 * sc, 10.0 * sc, 300.0 * sc, 80.0 * sc); // px, bottom-left
            let ms_h = gh / 50.0; // 50 ms full height
            let mut v: Vec<OVert> = Vec::new();
            let mut rect = |x0: f32, y0: f32, x1: f32, y1: f32, c: [f32; 4]| {
                let p = |x: f32, y: f32| [x / w * 2.0 - 1.0, y / h * 2.0 - 1.0];
                for (x, y) in [(x0, y0), (x1, y0), (x1, y1), (x0, y0), (x1, y1), (x0, y1)] {
                    v.push(OVert { p: p(x, y), c });
                }
            };
            rect(gx, gy, gx + gw, gy + gh, [0.0, 0.0, 0.0, 0.45]);
            let n = self.history.len();
            let bw = gw / 240.0;
            for (i, &ms) in self.history.iter().enumerate() {
                let x = gx + gw - (n - i) as f32 * bw;
                let c = if ms > 33.4 { [1.0, 0.2, 0.2, 0.9] } else if ms > 16.8 { [1.0, 0.8, 0.2, 0.9] } else { [0.3, 1.0, 0.4, 0.9] };
                rect(x, gy, x + bw, gy + (ms * ms_h).min(gh), c);
            }
            rect(gx, gy + 16.67 * ms_h, gx + gw, gy + 16.67 * ms_h + sc, [1.0, 1.0, 1.0, 0.6]);
            rect(gx, gy + 33.3 * ms_h, gx + gw, gy + 33.3 * ms_h + sc, [1.0, 1.0, 1.0, 0.35]);
            // streaming bar: pending loads (white, 1 px per node, capped)
            let pend = (self.ready.len() + self.loader.in_flight()) as f32;
            rect(gx, gy + gh + 2.0 * sc, gx + (pend * sc).min(gw), gy + gh + 5.0 * sc, [1.0, 1.0, 1.0, 0.7]);
            let mem = self.resident_bytes as f32 / (self.args.mem_mb << 20) as f32;
            rect(gx, gy + gh + 7.0 * sc, gx + gw * mem.min(1.0), gy + gh + 10.0 * sc, [0.4, 0.7, 1.0, 0.7]);
            v.truncate(6 * 512);
            g.queue.write_buffer(&g.overlay_buf, 0, bytemuck::cast_slice(&v));
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("overlay"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &view, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store } })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            rp.set_pipeline(&g.overlay);
            rp.set_vertex_buffer(0, g.overlay_buf.slice(..));
            rp.draw(0..v.len() as u32, 0..1);
        }
        // screenshot
        let auto_shot = self.args.screenshot.clone().filter(|_| !self.shot_done && self.started.elapsed().as_secs_f32() >= self.args.after && g.copy_src);
        let manual = auto_shot.is_none() && self.shot_req && g.copy_src;
        self.shot_req = false;
        let shot = if manual {
            let dir = self.args.dir.join("screenshots");
            std::fs::create_dir_all(&dir)?;
            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
            Some(dir.join(format!("shot_{}_{:03}.png", t.as_secs(), t.subsec_millis())))
        } else {
            auto_shot
        };
        let readback = shot.as_ref().map(|_| {
            let (w, h) = (g.config.width, g.config.height);
            let bpr = (w * 4).div_ceil(256) * 256;
            let buf = g.device.create_buffer(&wgpu::BufferDescriptor { label: None, size: (bpr * h) as u64, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
            enc.copy_texture_to_buffer(frame.texture.as_image_copy(), wgpu::ImageCopyBuffer { buffer: &buf, layout: wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(bpr), rows_per_image: Some(h) } }, wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 });
            (buf, w, h, bpr)
        });
        if let Some(i) = tslot {
            let s = &g.timer.slots[i];
            enc.resolve_query_set(&s.qs, 0..2, &s.resolve, 0);
            enc.copy_buffer_to_buffer(&s.resolve, 0, &s.read, 0, 16);
        }
        g.queue.submit([enc.finish()]);
        if let Some(i) = tslot {
            let s = &g.timer.slots[i];
            s.state.store(1, std::sync::atomic::Ordering::Release);
            let st = s.state.clone();
            s.read.slice(..).map_async(wgpu::MapMode::Read, move |r| st.store(if r.is_ok() { 2 } else { 0 }, std::sync::atomic::Ordering::Release));
        }
        self.stats.cpu_ms = t_cpu.elapsed().as_secs_f32() * 1e3 - self.stats.acquire_ms;
        frame.present();
        if let (Some(path), Some((buf, w, h, bpr))) = (shot, readback) {
            let slice = buf.slice(..);
            slice.map_async(wgpu::MapMode::Read, |_| {});
            g.device.poll(wgpu::Maintain::Wait);
            let data = slice.get_mapped_range();
            let bgra = matches!(g.config.format, wgpu::TextureFormat::Bgra8UnormSrgb | wgpu::TextureFormat::Bgra8Unorm);
            let mut img = image::RgbaImage::new(w, h);
            for y in 0..h {
                for x in 0..w {
                    let i = (y * bpr + x * 4) as usize;
                    let p = if bgra { [data[i + 2], data[i + 1], data[i], 255] } else { [data[i], data[i + 1], data[i + 2], 255] };
                    img.put_pixel(x, y, image::Rgba(p));
                }
            }
            img.save(&path)?;
            println!("screenshot: {} ({}x{}), {} draws, {:.1} M quads, pos {:?}", path.display(), w, h, self.stats.draws, self.stats.quads as f64 / 1e6, self.cam.pos);
            if !manual {
                self.shot_done = true;
                if self.bench.is_none() {
                    el.exit();
                }
            }
        }

        self.stats.pending = (self.ready.len() + self.loader.in_flight()) as u32;
        self.stats.resident_mb = self.resident_bytes as f32 / 1048576.0;
        if self.title_at.elapsed().as_secs_f32() > 0.5 {
            self.title_at = Instant::now();
            let mut h: Vec<f32> = self.history.iter().copied().collect();
            h.sort_by(|a, b| a.total_cmp(b));
            let p = |q: f32| h[((h.len() - 1) as f32 * q) as usize];
            g.window.set_title(&format!(
                "Dürer viewer | {:.1} ms (p50 {:.1}, p99 {:.1}), GPU {:.1} ms | {} draws, {:.1} M tris | {:.0} MB resident, {} pending | ({:.0}, {:.0}, {:.0}) speed {:.0}{}",
                self.stats.dt_ms,
                p(0.5),
                p(0.99),
                self.stats.gpu_ms,
                self.stats.draws,
                self.stats.quads as f64 * 2.0 / 1e6,
                self.stats.resident_mb,
                self.stats.pending,
                self.cam.pos[0],
                self.cam.pos[1],
                self.cam.pos[2],
                self.cam.speed,
                if self.debug { " | LOD tint" } else { "" }
            ));
        }
        Ok(())
    }

    fn finish_bench(&mut self) -> Result<()> {
        fn pct(fr: &[&FrameStats], q: f32) -> f32 {
            let mut v: Vec<f32> = fr.iter().map(|s| s.gpu_ms).collect();
            v.sort_by(|a, b| a.total_cmp(b));
            v[((v.len() - 1) as f32 * q).round() as usize]
        }
        let Some(b) = self.bench.take() else { return Ok(()) };
        let (w, h) = (self.gpu.config.width, self.gpu.config.height);
        let mut report = serde_json::json!({
            "bench": b.name, "cache": self.args.dir.display().to_string(), "info": self.cache.info,
            "size_px": [w, h], "px_threshold": self.args.px, "fov": self.args.fov, "vsync": self.args.vsync,
            "upload_mb_per_frame": self.args.upload_mb, "mem_mb": self.args.mem_mb, "threads": self.args.threads,
            "segments": {}
        });
        println!("bench {} at {}x{} px, --px {}:", b.name, w, h, self.args.px);
        let mut names: Vec<String> = b.segments.iter().map(|s| s.0.clone()).collect();
        names.push("all".into());
        for name in names {
            let fr: Vec<&FrameStats> = b.frames.iter().filter(|f| name == "all" || f.0 == name).map(|f| &f.1).collect();
            if fr.is_empty() {
                continue;
            }
            let mut dt: Vec<f32> = fr.iter().map(|f| f.dt_ms).collect();
            dt.sort_by(|a, b| a.total_cmp(b));
            let p = |q: f32| dt[((dt.len() - 1) as f32 * q).round() as usize];
            let mean = dt.iter().sum::<f32>() / dt.len() as f32;
            let avg = |f: &dyn Fn(&FrameStats) -> f64| fr.iter().map(|s| f(s)).sum::<f64>() / fr.len() as f64;
            let maxv = |f: &dyn Fn(&FrameStats) -> f64| fr.iter().map(|s| f(s)).fold(0.0, f64::max);
            let cost_p99 = {
                let mut c: Vec<f32> = fr.iter().map(|s| s.cpu_ms.max(s.gpu_ms)).collect();
                c.sort_by(|a, b| a.total_cmp(b));
                c[((c.len() - 1) as f32 * 0.99).round() as usize]
            };
            let seg = serde_json::json!({
                "frames": dt.len(), "fps_mean": 1000.0 / mean, "ms_mean": mean, "ms_p50": p(0.5), "ms_p95": p(0.95), "ms_p99": p(0.99), "ms_max": p(1.0),
                "frames_over_16_7ms": dt.iter().filter(|&&d| d > 16.7).count(), "frames_over_33ms": dt.iter().filter(|&&d| d > 33.3).count(),
                "gpu_ms_mean": avg(&|s| s.gpu_ms as f64), "gpu_ms_p95": pct(&fr, 0.95), "gpu_ms_p99": pct(&fr, 0.99), "gpu_ms_max": maxv(&|s| s.gpu_ms as f64),
                "cost_ms_p99": cost_p99,
                "cost_ms_max": maxv(&|s| s.cpu_ms.max(s.gpu_ms) as f64),
                "cost_over_16_7ms": fr.iter().filter(|s| s.cpu_ms.max(s.gpu_ms) > 16.7).count(),
                "cpu_ms_mean": avg(&|s| s.cpu_ms as f64), "cpu_ms_max": maxv(&|s| s.cpu_ms as f64),
                "draws_mean": avg(&|s| s.draws as f64), "draws_max": maxv(&|s| s.draws as f64),
                "mtris_mean": avg(&|s| s.quads as f64 * 2e-6), "mtris_max": maxv(&|s| s.quads as f64 * 2e-6),
                "upload_mb_total": fr.iter().map(|s| s.uploaded_mb as f64).sum::<f64>(), "upload_ms_max": maxv(&|s| s.upload_ms as f64),
                "pending_max": maxv(&|s| s.pending as f64), "resident_mb_max": maxv(&|s| s.resident_mb as f64),
                "level_mix_mean": (0..9).map(|l| avg(&|s| s.level_mix[l] as f64)).collect::<Vec<_>>(),
            });
            println!(
                "  {name:5} {:5} frames  {:6.1} fps  mean {:5.2} ms  p50 {:5.2}  p95 {:5.2}  p99 {:5.2}  max {:6.2}  >16.7ms {:4}  >33ms {:3}  | GPU mean {:5.2} p99 {:5.2} max {:5.2} | CPU work mean {:4.2} max {:5.2} | cost>16.7 {} | draws {:5.0}  {:5.1} M tris  upload {:6.0} MB",
                dt.len(),
                1000.0 / mean,
                mean,
                p(0.5),
                p(0.95),
                p(0.99),
                p(1.0),
                seg["frames_over_16_7ms"],
                seg["frames_over_33ms"],
                seg["gpu_ms_mean"].as_f64().unwrap_or(0.0),
                seg["gpu_ms_p99"].as_f64().unwrap_or(0.0),
                seg["gpu_ms_max"].as_f64().unwrap_or(0.0),
                seg["cpu_ms_mean"].as_f64().unwrap_or(0.0),
                seg["cpu_ms_max"].as_f64().unwrap_or(0.0),
                seg["cost_over_16_7ms"],
                seg["draws_mean"].as_f64().unwrap_or(0.0),
                seg["mtris_mean"].as_f64().unwrap_or(0.0),
                seg["upload_mb_total"].as_f64().unwrap_or(0.0)
            );
            report["segments"][name] = seg;
        }
        if let Some(p) = &self.args.bench_out {
            std::fs::write(p, serde_json::to_string_pretty(&report)?)?;
            println!("bench report: {}", p.display());
        }
        Ok(())
    }

    fn set_grab(&mut self, on: bool) {
        let w = &self.gpu.window;
        if on {
            if w.set_cursor_grab(CursorGrabMode::Locked).or_else(|_| w.set_cursor_grab(CursorGrabMode::Confined)).is_ok() {
                w.set_cursor_visible(false);
                self.grabbed = true;
            }
        } else {
            let _ = w.set_cursor_grab(CursorGrabMode::None);
            w.set_cursor_visible(true);
            self.grabbed = false;
        }
    }
}

// ---------------------------------------------------------------- winit glue

struct App {
    args: Args,
    state: Option<State>,
    error: Option<anyhow::Error>,
}

impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.state.is_some() {
            return;
        }
        let attrs = Window::default_attributes().with_title("Dürer viewer").with_inner_size(winit::dpi::LogicalSize::new(self.args.size.0, self.args.size.1));
        let r = el.create_window(attrs).map_err(anyhow::Error::from).and_then(|w| State::new(Arc::new(w), self.args.clone()));
        match r {
            Ok(mut s) => {
                // Minecraft starts with the mouse captured
                if s.bench.is_none() && s.args.screenshot.is_none() {
                    s.set_grab(true);
                }
                self.state = Some(s)
            }
            Err(e) => {
                self.error = Some(e);
                el.exit();
            }
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let Some(s) = self.state.as_mut() else { return };
        match event {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::Resized(sz) => s.gpu.resize(sz.width, sz.height),
            WindowEvent::RedrawRequested => {
                if let Err(e) = s.frame(el) {
                    self.error = Some(e);
                    el.exit();
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if let PhysicalKey::Code(k) = event.physical_key {
                    if event.state == ElementState::Pressed {
                        if !s.keys.contains(&k) {
                            match k {
                                KeyCode::Escape => {
                                    if s.grabbed {
                                        s.set_grab(false)
                                    } else {
                                        el.exit()
                                    }
                                }
                                KeyCode::F1 => s.hud = !s.hud,
                                KeyCode::F2 => s.shot_req = true,
                                KeyCode::F3 => s.debug = !s.debug,
                                KeyCode::ControlLeft | KeyCode::ControlRight => s.sprint = true,
                                KeyCode::KeyW => {
                                    let now = Instant::now();
                                    if s.last_w.is_some_and(|t| now.duration_since(t).as_secs_f32() < DOUBLE_TAP) {
                                        s.sprint = true;
                                    }
                                    s.last_w = Some(now);
                                }
                                KeyCode::KeyP => println!("--pos {:.1},{:.1},{:.1} --look {:.1},{:.1}", s.cam.pos[0], s.cam.pos[1], s.cam.pos[2], s.cam.yaw.to_degrees(), s.cam.pitch.to_degrees()),
                                KeyCode::KeyV => {
                                    s.args.vsync = !s.args.vsync;
                                    s.gpu.config.present_mode = if s.args.vsync { wgpu::PresentMode::AutoVsync } else { wgpu::PresentMode::AutoNoVsync };
                                    s.gpu.surface.configure(&s.gpu.device, &s.gpu.config);
                                }
                                _ => {}
                            }
                        }
                        s.keys.insert(k);
                    } else {
                        s.keys.remove(&k);
                    }
                }
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } if !s.grabbed && s.bench.is_none() => s.set_grab(true),
            WindowEvent::MouseInput { state, button: MouseButton::Right, .. } => s.looking = state == ElementState::Pressed,
            WindowEvent::MouseWheel { delta, .. } => {
                let d = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(p) => p.y as f32 / 40.0,
                };
                s.cam.speed = (s.cam.speed * 1.15f32.powf(d)).clamp(1.0, 5000.0);
            }
            WindowEvent::Focused(false) => {
                s.keys.clear();
                s.sprint = false;
                s.set_grab(false);
            }
            _ => {}
        }
    }

    fn device_event(&mut self, _el: &ActiveEventLoop, _id: winit::event::DeviceId, event: DeviceEvent) {
        let Some(s) = self.state.as_mut() else { return };
        if let DeviceEvent::MouseMotion { delta } = event {
            if (s.looking || s.grabbed) && s.bench.is_none() {
                s.cam.yaw += delta.0 as f32 * 0.003;
                s.cam.pitch = (s.cam.pitch - delta.1 as f32 * 0.003).clamp(-1.55, 1.55);
            }
        }
    }

    fn about_to_wait(&mut self, _el: &ActiveEventLoop) {
        if let Some(s) = &self.state {
            s.gpu.window.request_redraw();
        }
    }
}

fn main() -> Result<()> {
    let args = parse_args()?;
    let el = EventLoop::new()?;
    el.set_control_flow(ControlFlow::Poll);
    let mut app = App { args, state: None, error: None };
    el.run_app(&mut app)?;
    if let Some(e) = app.error {
        return Err(e);
    }
    Ok(())
}
