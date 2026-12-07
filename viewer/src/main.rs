//! Dürer viewer: real-time rasterised viewer for Dürer viewer caches (`duerer export --viewer-cache`).
//!
//! usage: viewer <cache dir> [--px 4] [--mem-mb 8192] [--upload-mb 64] [--threads 6]
//!               [--size 1600x900] [--vsync off] [--bench low|high|turn|horizon|all [--bench-out f.json] [--bench-center x,z]]
//!               [--pos x,y,z] [--look yaw,pitch] [--screenshot out.png [--after 5]] [--lod-tint]
//!               [--fade 0.35] [--exposure 0.72] [--no-fx] [--no-pbr] [--sun elevation,azimuth] [--version]
//!
//! Controls (Minecraft creative flight): click into the window to capture the mouse, mouse look,
//! WASD move horizontally, Space up, Shift down, Ctrl or double-tap W sprint, mouse wheel fly speed,
//! F1 hide HUD, F2 screenshot (<cache>/screenshots/), F3 tint by LOD level, F4 shadows, F6 SSAO,
//! F7 bloom, F8 LabPBR, Tab toggle Inspector, [ / ] sun lower / higher, Shift+[ / ] sun around,
//! Esc release mouse + open Inspector (Esc again or Cmd+Q quit), V toggle vsync, P print camera.
// House style for dense geometry / GPU code: index loops over parallel arrays, wide helper
// signatures and tuple types are deliberate; clippy's alternatives are not clearer here.
#![allow(
    clippy::too_many_arguments,
    clippy::type_complexity,
    clippy::needless_range_loop,
    clippy::field_reassign_with_default,
    clippy::large_enum_variant,
    clippy::chunks_exact_to_as_chunks
)]

mod cache;
mod render;
mod ui;

use anyhow::{Context, Result};
use cache::{Cache, Loader, cell_size, quant_scale};
use render::{Globals, Gpu, OVert, Push};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use ui::{Ui, UiModel};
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

fn translate(t: [f32; 3]) -> M4 {
    [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [t[0], t[1], t[2], 1.0]]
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
    fade: f32,
    exposure: f32,
    fx: bool,
    fx_list: Option<String>,
    pbr: bool,
    sun: (f32, f32),
}

fn parse_args() -> Result<Args> {
    let mut a = Args {
        dir: PathBuf::new(),
        px: 4.0,
        mem_mb: 8192,
        upload_mb: 64,
        threads: 6,
        size: (1600, 900),
        vsync: true,
        bench: None,
        bench_out: None,
        pos: None,
        look: None,
        screenshot: None,
        after: 5.0,
        fov: 70.0,
        lod_tint: false,
        bench_center: None,
        fade: 0.35,
        exposure: 0.72,
        fx: true,
        fx_list: None,
        pbr: true,
        sun: (48.0, 35.0),
    };
    let mut it = std::env::args().skip(1);
    let mut dir = None;
    let floats = |s: &str| -> Result<Vec<f32>> { s.split(',').map(|v| v.trim().parse::<f32>().map_err(Into::into)).collect() };
    while let Some(s) = it.next() {
        let mut val = || it.next().with_context(|| format!("{s} needs a value"));
        match s.as_str() {
            "--version" | "-V" => {
                println!("viewer {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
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
            "--fade" => a.fade = val()?.parse()?,
            "--exposure" => a.exposure = val()?.parse()?,
            "--no-fx" => a.fx = false,
            "--fx" => a.fx_list = Some(val()?),
            "--no-pbr" => a.pbr = false,
            "--sun" => {
                let v = floats(&val()?)?;
                a.sun = (v[0], v[1]);
            }
            "--bench-center" => {
                let v = floats(&val()?)?;
                a.bench_center = Some((v[0], v[1]));
            }
            "-h" | "--help" => {
                println!("{}", include_str!("main.rs").lines().take(12).map(|l| l.trim_start_matches("//!").trim_start_matches(' ')).collect::<Vec<_>>().join("\n"));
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

fn box_visible(planes: &[[f32; 4]], lo: [f32; 3], hi: [f32; 3]) -> bool {
    planes.iter().all(|p| {
        let x = if p[0] > 0.0 { hi[0] } else { lo[0] };
        let y = if p[1] > 0.0 { hi[1] } else { lo[1] };
        let z = if p[2] > 0.0 { hi[2] } else { lo[2] };
        p[0] * x + p[1] * y + p[2] * z + p[3] >= 0.0
    })
}

/// General 4x4 inverse (cofactors), column-major.
fn inverse(m: &M4) -> M4 {
    let a: [f64; 16] = std::array::from_fn(|i| m[i / 4][i % 4] as f64);
    let mut inv = [0.0f64; 16];
    inv[0] = a[5] * a[10] * a[15] - a[5] * a[11] * a[14] - a[9] * a[6] * a[15] + a[9] * a[7] * a[14] + a[13] * a[6] * a[11] - a[13] * a[7] * a[10];
    inv[4] = -a[4] * a[10] * a[15] + a[4] * a[11] * a[14] + a[8] * a[6] * a[15] - a[8] * a[7] * a[14] - a[12] * a[6] * a[11] + a[12] * a[7] * a[10];
    inv[8] = a[4] * a[9] * a[15] - a[4] * a[11] * a[13] - a[8] * a[5] * a[15] + a[8] * a[7] * a[13] + a[12] * a[5] * a[11] - a[12] * a[7] * a[9];
    inv[12] = -a[4] * a[9] * a[14] + a[4] * a[10] * a[13] + a[8] * a[5] * a[14] - a[8] * a[6] * a[13] - a[12] * a[5] * a[10] + a[12] * a[6] * a[9];
    inv[1] = -a[1] * a[10] * a[15] + a[1] * a[11] * a[14] + a[9] * a[2] * a[15] - a[9] * a[3] * a[14] - a[13] * a[2] * a[11] + a[13] * a[3] * a[10];
    inv[5] = a[0] * a[10] * a[15] - a[0] * a[11] * a[14] - a[8] * a[2] * a[15] + a[8] * a[3] * a[14] + a[12] * a[2] * a[11] - a[12] * a[3] * a[10];
    inv[9] = -a[0] * a[9] * a[15] + a[0] * a[11] * a[13] + a[8] * a[1] * a[15] - a[8] * a[3] * a[13] - a[12] * a[1] * a[11] + a[12] * a[3] * a[9];
    inv[13] = a[0] * a[9] * a[14] - a[0] * a[10] * a[13] - a[8] * a[1] * a[14] + a[8] * a[2] * a[13] + a[12] * a[1] * a[10] - a[12] * a[2] * a[9];
    inv[2] = a[1] * a[6] * a[15] - a[1] * a[7] * a[14] - a[5] * a[2] * a[15] + a[5] * a[3] * a[14] + a[13] * a[2] * a[7] - a[13] * a[3] * a[6];
    inv[6] = -a[0] * a[6] * a[15] + a[0] * a[7] * a[14] + a[4] * a[2] * a[15] - a[4] * a[3] * a[14] - a[12] * a[2] * a[7] + a[12] * a[3] * a[6];
    inv[10] = a[0] * a[5] * a[15] - a[0] * a[7] * a[13] - a[4] * a[1] * a[15] + a[4] * a[3] * a[13] + a[12] * a[1] * a[7] - a[12] * a[3] * a[5];
    inv[14] = -a[0] * a[5] * a[14] + a[0] * a[6] * a[13] + a[4] * a[1] * a[14] - a[4] * a[2] * a[13] - a[12] * a[1] * a[6] + a[12] * a[2] * a[5];
    inv[3] = -a[1] * a[6] * a[11] + a[1] * a[7] * a[10] + a[5] * a[2] * a[11] - a[5] * a[3] * a[10] - a[9] * a[2] * a[7] + a[9] * a[3] * a[6];
    inv[7] = a[0] * a[6] * a[11] - a[0] * a[7] * a[10] - a[4] * a[2] * a[11] + a[4] * a[3] * a[10] + a[8] * a[2] * a[7] - a[8] * a[3] * a[6];
    inv[11] = -a[0] * a[5] * a[11] + a[0] * a[7] * a[9] + a[4] * a[1] * a[11] - a[4] * a[3] * a[9] - a[8] * a[1] * a[7] + a[8] * a[3] * a[5];
    inv[15] = a[0] * a[5] * a[10] - a[0] * a[6] * a[9] - a[4] * a[1] * a[10] + a[4] * a[2] * a[9] + a[8] * a[1] * a[6] - a[8] * a[2] * a[5];
    let det = a[0] * inv[0] + a[1] * inv[4] + a[2] * inv[8] + a[3] * inv[12];
    let k = if det.abs() > 1e-30 { 1.0 / det } else { 0.0 };
    std::array::from_fn(|c| std::array::from_fn(|r| (inv[c * 4 + r] * k) as f32))
}

/// Far distance of each shadow cascade (blocks from the camera).
const CASCADE_FAR: [f32; 4] = [24.0, 80.0, 280.0, 1000.0];
/// Shadow casters outside the view use a coarser level than the view (pixel threshold factor).
const SHADOW_LOD: f32 = 2.0;
/// Shadow boxes reach this far beyond their sphere towards the sun (casters outside the view).
const SHADOW_REACH: f64 = 420.0;

struct Cascade {
    m: M4,
    center: [f64; 3],
    planes: Vec<[f32; 4]>,
    far: f32,
    r: f32,
}

/// Stable cascaded shadow maps: one bounding sphere per slice [0, far] of the view, texel-snapped
/// in light space; matrices are camera-relative like the view.
fn cascades(cam: &Camera, sun: [f32; 3], aspect: f32, fov_deg: f32) -> Vec<Cascade> {
    let l = [sun[0] as f64, sun[1] as f64, sun[2] as f64];
    let lx = {
        let v = [l[2], 0.0, -l[0]];
        let n = (v[0] * v[0] + v[2] * v[2]).sqrt().max(1e-9);
        [v[0] / n, 0.0, v[2] / n]
    };
    let ly = [l[1] * lx[2] - l[2] * lx[1], l[2] * lx[0] - l[0] * lx[2], l[0] * lx[1] - l[1] * lx[0]];
    let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let p = [cam.pos[0] as f64, cam.pos[1] as f64, cam.pos[2] as f64];
    let f = cam.forward();
    let tv = (fov_deg as f64).to_radians() / 2.0;
    let tv = tv.tan();
    let th = tv * aspect as f64;
    let size = render::SHADOW_SIZE as f64;
    CASCADE_FAR
        .iter()
        .map(|&far| {
            let far = far as f64;
            let c = [p[0] + f[0] as f64 * far * 0.5, p[1] + f[1] as f64 * far * 0.5, p[2] + f[2] as f64 * far * 0.5];
            let r = ((far * 0.5).powi(2) + (far * th).powi(2) + (far * tv).powi(2)).sqrt();
            let texel = 2.0 * r / size;
            let cx = (dot(c, lx) / texel).floor() * texel;
            let cy = (dot(c, ly) / texel).floor() * texel;
            let cz = dot(c, l);
            let (ox, oy, oz) = (cx - dot(p, lx), cy - dot(p, ly), cz - dot(p, l));
            let e = SHADOW_REACH;
            let span = 2.0 * r + e;
            let rows = [
                [lx[0] / r, lx[1] / r, lx[2] / r, -ox / r],
                [ly[0] / r, ly[1] / r, ly[2] / r, -oy / r],
                [-l[0] / span, -l[1] / span, -l[2] / span, (r + e + oz) / span],
                [0.0, 0.0, 0.0, 1.0],
            ];
            let m: M4 = std::array::from_fn(|col| std::array::from_fn(|row| rows[row][col] as f32));
            let rw = |i: usize| -> [f32; 4] { std::array::from_fn(|k| rows[i][k] as f32) };
            let add = |a: [f32; 4], b: [f32; 4], s: f32| -> [f32; 4] { std::array::from_fn(|k| a[k] + s * b[k]) };
            let (r0, r1, r2, r3) = (rw(0), rw(1), rw(2), rw(3));
            let planes = vec![add(r3, r0, 1.0), add(r3, r0, -1.0), add(r3, r1, 1.0), add(r3, r1, -1.0), r2, add(r3, r2, -1.0)];
            Cascade { m, center: c, planes, far: far as f32, r: r as f32 }
        })
        .collect()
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
    fading: u32,
    shadow_draws: u32,
    shadow_quads: u64,
    splats: u64,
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
    inspector: bool,
    ui: Ui,
    shot_req: bool,
    fov_now: f32,
    /// LOD cross-fade per node: visibility 0..1, direction, last frame it was drawn
    fade: Vec<f32>,
    fade_in: Vec<bool>,
    drawn_frame: Vec<u64>,
    prev_drawn: Vec<u32>,
    fx_shadows: bool,
    /// per cascade: matrix, far, radius, camera position it was rendered at
    shadow_m: [Option<(M4, f32, f32, [f32; 3], [f64; 3])>; render::CASCADES],
    shadow_sun: [f32; 3],
    /// split state of shadow casters outside the view (hysteresis like the view's)
    shadow_split: Vec<bool>,
    /// per cascade: nodes it waited for when last rendered (redraw once they arrive)
    shadow_missing: [Vec<u32>; render::CASCADES],
    /// far cascade drawn while view tiles inside it were fading: redraw once they settle
    shadow_dirty: [bool; render::CASCADES],
    fx_ao: bool,
    fx_bloom: bool,
    fx_pbr: bool,
    fx_splats: bool,
    /// sun elevation / azimuth in degrees
    sun: (f32, f32),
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
        println!(
            "cache: {} nodes, {} roots (level {}), {} materials, max quads/node {}, open {:.0} ms\n  {}",
            cache.nodes.len(),
            cache.roots.len(),
            cache.max_level,
            cache.materials.len(),
            cache.max_quads,
            t.elapsed().as_secs_f64() * 1e3,
            cache.info
        );
        let gpu = Gpu::new(window, &cache, &args)?;
        let ui = Ui::new(&gpu.window, &gpu.device, gpu.config.format);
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
            inspector: false,
            ui,
            shot_req: false,
            fov_now: args.fov,
            fade: vec![0.0; n],
            fade_in: vec![true; n],
            drawn_frame: vec![u64::MAX; n],
            prev_drawn: Vec::new(),
            shadow_m: [None; render::CASCADES],
            shadow_sun: [0.0; 3],
            shadow_split: vec![false; n],
            shadow_missing: Default::default(),
            shadow_dirty: [false; render::CASCADES],
            fx_shadows: args.fx && args.fx_list.as_ref().is_none_or(|l| l.contains("shadows")),
            fx_ao: args.fx && args.fx_list.as_ref().is_none_or(|l| l.contains("ao")),
            fx_bloom: args.fx && args.fx_list.as_ref().is_none_or(|l| l.contains("bloom")),
            fx_pbr: args.pbr,
            fx_splats: std::env::var("DV_NO_SPLATS").is_err(),
            sun: args.sun,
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
        let buf =
            l.buf.unwrap_or_else(|| self.gpu.device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 4, usage: wgpu::BufferUsages::VERTEX, mapped_at_creation: false }));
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

    fn sun_dir(&self) -> [f32; 3] {
        let (e, a) = (self.sun.0.to_radians(), self.sun.1.to_radians());
        [e.cos() * a.sin(), e.sin(), e.cos() * a.cos()]
    }

    /// Was a parent / ancestor or a child of this node drawn in frame `f` (a LOD transition)?
    fn lod_neighbour_drawn(&self, id: u32, f: u64) -> bool {
        let nodes = &self.cache.nodes;
        let mut p = nodes[id as usize].parent;
        while p != u32::MAX {
            if self.drawn_frame[p as usize] == f {
                return true;
            }
            p = nodes[p as usize].parent;
        }
        nodes[id as usize].children.iter().any(|&c| self.drawn_frame[c as usize] == f || nodes[c as usize].children.iter().any(|&cc| self.drawn_frame[cc as usize] == f))
    }

    /// Shadow casters outside the view frustum (inside it the view's own draws cast, so shadows
    /// change level together with what is seen). Own split state with the view's hysteresis, so
    /// casters do not flip between levels; missing children are requested (low priority).
    /// Returns (casters, missing nodes this cascade waits for).
    fn shadow_outside(
        &mut self,
        planes: &[[f32; 4]],
        view_planes: &[[f32; 4]],
        cam: [f32; 3],
        ppb_k: f32,
        thr: f32,
        min_cell: f32,
        wanted: &mut Vec<(f32, u32)>,
    ) -> (Vec<u32>, Vec<u32>) {
        let mut out = Vec::new();
        let mut missing = Vec::new();
        let mut stack: Vec<u32> = self.cache.roots.clone();
        while let Some(id) = stack.pop() {
            let i = id as usize;
            let (lo, hi) = {
                let n = &self.cache.nodes[i];
                (sub(n.lo, cam), sub(n.hi, cam))
            };
            if !box_visible(planes, lo, hi) {
                continue;
            }
            let level = self.cache.nodes[i].level;
            let in_view = box_visible(view_planes, lo, hi);
            if in_view {
                // the view decided this node: drawn by the view (cast via its draws), or split
                if self.split[i] && self.drawn_frame[i] != self.frame {
                    stack.extend_from_slice(&self.cache.nodes[i].children);
                }
                continue;
            }
            let d = box_distance(lo, hi).max(0.01);
            let px = cell_size(level) * ppb_k / d;
            let was = self.shadow_split[i];
            let want = level > 0 && cell_size(level - 1) >= min_cell && if was { px > thr * 0.8 } else { px > thr * 1.2 };
            self.shadow_split[i] = want;
            self.last_used[i] = self.frame;
            if want {
                let n = &self.cache.nodes[i];
                if n.children.iter().all(|&c| self.is_ready(c)) {
                    stack.extend_from_slice(&n.children);
                    continue;
                }
                for &c in &n.children {
                    self.last_used[c as usize] = self.frame;
                    if !self.is_ready(c) {
                        missing.push(c);
                        if !self.queued[c as usize] {
                            wanted.push((px * 0.25, c));
                        }
                    }
                }
            }
            if (self.cache.nodes[i].qo > 0 || self.cache.nodes[i].ns > 0) && self.resident[i].is_some() {
                out.push(id);
            }
        }
        (out, missing)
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
        let aspect = self.gpu.config.width as f32 / self.gpu.config.height as f32;
        let vp = self.cam.viewproj(aspect, self.fov_now);
        let planes = frustum_planes(&vp);
        let ppb_k = self.gpu.config.height as f32 / (2.0 * (self.fov_now.to_radians() / 2.0).tan());
        let thr = self.args.px;
        let cam = self.cam.pos;
        let mut sel: Vec<(f32, u32)> = Vec::new();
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
                sel.push((d, id));
            }
        }

        // ---- LOD cross-fade: new levels dither in while the replaced ones dither out ----
        let step = if self.args.fade > 0.0 { dt.min(0.1) / self.args.fade } else { 1.0 };
        let prev = self.frame.wrapping_sub(1);
        let mut draws: Vec<(f32, u32, f32)> = Vec::with_capacity(sel.len() + 64);
        for &(d, id) in &sel {
            let i = id as usize;
            if self.drawn_frame[i] != prev {
                // appearing: fade only when it replaces another level (not after culling)
                self.fade[i] = if self.lod_neighbour_drawn(id, prev) { 0.0 } else { 1.0 };
            }
            self.fade_in[i] = true;
            self.fade[i] = (self.fade[i] + step).min(1.0);
            self.drawn_frame[i] = self.frame;
            draws.push((d, id, self.fade[i]));
        }
        let mut fading_out = 0u32;
        for id in std::mem::take(&mut self.prev_drawn) {
            let i = id as usize;
            if self.drawn_frame[i] == self.frame || self.resident[i].is_none() {
                continue;
            }
            let n = &self.cache.nodes[i];
            let (lo, hi) = (sub(n.lo, cam), sub(n.hi, cam));
            if !box_visible(&planes, lo, hi) {
                continue;
            }
            self.fade_in[i] = false;
            self.fade[i] -= step;
            if self.fade[i] <= 0.0 {
                self.fade[i] = 0.0;
                continue;
            }
            self.drawn_frame[i] = self.frame;
            self.last_used[i] = self.frame;
            fading_out += 1;
            draws.push((box_distance(lo, hi).max(0.01), id, -self.fade[i]));
        }
        self.prev_drawn = draws.iter().map(|d| d.1).collect();
        self.stats.fading = fading_out;
        if std::env::var("DV_DEBUG").is_ok() && self.frame.is_multiple_of(60) {
            let fin = draws.iter().filter(|d| d.2 > 0.0 && d.2 < 1.0).count();
            eprintln!("fade: {} fading in, {} fading out, {} drawn", fin, fading_out, draws.len());
        }

        // ---- eviction (LRU over nodes not visited for a while) ----
        if self.frame.is_multiple_of(30) && self.resident_bytes > self.args.mem_mb << 20 {
            let mut cand: Vec<(u64, u32)> = (0..self.resident.len() as u32)
                .filter(|&i| self.resident[i as usize].is_some() && self.cache.nodes[i as usize].level < self.cache.max_level && self.last_used[i as usize] + 60 < self.frame)
                .map(|i| (self.last_used[i as usize], i))
                .collect();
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

        // ---- sun shadow cascades ----
        let sun = self.sun_dir();
        let casc = cascades(&self.cam, sun, aspect, self.fov_now);
        // The world is static, so a cascade stays valid until its box has drifted (camera moved or
        // turned): re-render the nearest cascade when it drifted 2 %, and at most one of the
        // far ones per frame (the most drifted, above 4 %). A cascade keeps the matrix it was
        // rendered with, so an older map stays consistent.
        let mut shadow_draws: Vec<(usize, Vec<(u32, f32)>)> = Vec::new();
        if self.fx_shadows {
            let sun_moved = self.shadow_sun != sun;
            self.shadow_sun = sun;
            let drift = |i: usize, c: &Cascade| -> f64 {
                match &self.shadow_m[i] {
                    Some(st) if !sun_moved && st.1 == c.far => {
                        let d = [c.center[0] - st.4[0], c.center[1] - st.4[1], c.center[2] - st.4[2]];
                        (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt() / c.r as f64
                    }
                    _ => f64::INFINITY,
                }
            };
            // a cascade also needs redrawing when a caster it waited for has arrived, or (near
            // cascades) while view nodes inside it cross-fade
            let arrived = |i: usize| self.shadow_missing[i].iter().any(|&c| self.is_ready(c));
            let fading_in = |c: &Cascade| {
                draws.iter().any(|&(_, id, f)| {
                    f > -1.0 && f < 1.0 && {
                        let n = &self.cache.nodes[id as usize];
                        box_visible(&c.planes, sub(n.lo, cam), sub(n.hi, cam))
                    }
                })
            };
            let mut due: Vec<usize> = Vec::new();
            for i in 0..2 {
                if drift(i, &casc[i]) > if i == 0 { 0.02 } else { 0.04 } || arrived(i) || fading_in(&casc[i]) {
                    due.push(i);
                }
            }
            // far cascades take level switches at mid-fade only, so they must be redrawn once the
            // view's transitions inside them are over (else e.g. a coarse tile that was fading out
            // when the map was drawn keeps casting until the camera moves)
            let mut settled = [false; render::CASCADES];
            let mut dirty = self.shadow_dirty;
            for i in 2..casc.len() {
                if fading_in(&casc[i]) {
                    dirty[i] = true;
                } else if dirty[i] {
                    settled[i] = true;
                }
            }
            let far = (2..casc.len()).map(|i| (if arrived(i) || settled[i] { 1.0 } else { 0.0 } + drift(i, &casc[i]), i)).filter(|d| d.0 > 0.04).max_by(|a, b| a.0.total_cmp(&b.0));
            self.shadow_dirty = dirty;
            // far cascades: one every 2nd frame at most (they are large; a slightly older map
            // stays correct, uncovered edges fall back to the next cascade)
            if let Some((d, i)) = far
                && (self.frame.is_multiple_of(2) || d >= 1.0)
            {
                due.push(i);
            }
            // first frames / sun change: everything
            for i in 0..casc.len() {
                if (self.shadow_m[i].is_none() || sun_moved) && !due.contains(&i) {
                    due.push(i);
                }
            }
            for i in due {
                let c = &casc[i];
                let texel = 2.0 * c.r / render::SHADOW_SIZE as f32;
                // near cascades take the view's fades as they are (dithered casters + PCF blend the
                // shadow); far ones switch at mid-fade (they are not redrawn every frame)
                // far cascades: view nodes finer than 2 shadow texels are replaced by their resident
                // ancestor at that size (same coverage, fewer triangles)
                let mut seen = std::collections::HashSet::new();
                let mut list: Vec<(u32, f32)> = Vec::new();
                for &(_, id, f) in &draws {
                    let f = if i < 2 {
                        f
                    } else if f >= 0.5 || f < -0.5 {
                        1.0
                    } else {
                        continue;
                    };
                    let mut id = id;
                    let mut f = f;
                    if i >= 2 {
                        while cell_size(self.cache.nodes[id as usize].level) < texel * 2.0 {
                            let p = self.cache.nodes[id as usize].parent;
                            if p == u32::MAX || self.resident[p as usize].is_none() {
                                break;
                            }
                            id = p;
                            f = 1.0;
                        }
                    }
                    let n = &self.cache.nodes[id as usize];
                    if (n.qo > 0 || n.ns > 0) && seen.insert(id) && box_visible(&c.planes, sub(n.lo, cam), sub(n.hi, cam)) {
                        list.push((id, f));
                    }
                }
                let (outside, missing) = self.shadow_outside(&c.planes, &planes, cam, ppb_k, thr * SHADOW_LOD, texel * 2.0, &mut wanted);
                list.extend(outside.into_iter().map(|id| (id, 1.0)));
                shadow_draws.push((i, list));
                self.shadow_missing[i] = missing;
                self.shadow_dirty[i] = false;
                self.shadow_m[i] = Some((c.m, c.far, c.r, cam, c.center));
            }
            if std::env::var("DV_DEBUG").is_ok() && self.frame.is_multiple_of(120) {
                let q: Vec<String> = shadow_draws
                    .iter()
                    .map(|(ci, l)| format!("c{} {} draws {:.1} M quads", ci, l.len(), l.iter().map(|&(i, _)| self.cache.nodes[i as usize].qo as f64).sum::<f64>() / 1e6))
                    .collect();
                eprintln!("shadow cascades: {}", q.join(" | "));
            }
        }

        // prefetch: the parents' siblings are not needed; request in priority order (view first,
        // then shadow casters outside the view)
        self.loader.request(wanted);

        // ---- render ----
        draws.sort_by(|a, b| a.0.total_cmp(&b.0));
        let g = &self.gpu;
        let (sw, sh) = (g.config.width as f32, g.config.height as f32);
        let mut shadow_m = [[[0.0f32; 4]; 4]; render::CASCADES];
        let (mut far, mut rad) = ([0.0f32; 4], [0.0f32; 4]);
        for i in 0..render::CASCADES {
            if let Some((m, f, r, at, _)) = self.shadow_m[i] {
                // stored relative to the camera it was rendered at: shift to the current one
                shadow_m[i] = mul(&m, &translate(sub(cam, at)));
                far[i] = if self.fx_shadows { f } else { 0.0 };
                rad[i] = r;
            }
        }
        let wrap = |x: f32| (x as f64).rem_euclid(2048.0) as f32;
        let globals = Globals {
            viewproj: vp,
            inv_viewproj: inverse(&vp),
            shadow: shadow_m,
            sun: [sun[0], sun[1], sun[2], 0.55],
            sun_color: [1.0, 0.93, 0.82, 2.2],
            cam: [wrap(cam[0]), cam[1], wrap(cam[2]), self.started.elapsed().as_secs_f32()],
            params: [g.pages as f32, if self.debug { 1.0 } else { 0.0 }, if self.fx_pbr { 1.0 } else { 0.0 }, 3.0],
            cascades: far,
            cascade_r: rad,
            misc: [render::SHADOW_SIZE as f32, self.args.exposure, if self.fx_bloom { 0.05 } else { 0.0 }, if self.fx_ao { 1.0 } else { 0.0 }],
            screen: [sw, sh, 1.0 / sw, 1.0 / sh],
            fog: [1.0 / 7000.0, 1.0, g.pbr_pages as f32, 0.0],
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
        let ts_begin = |i: usize| wgpu::RenderPassTimestampWrites { query_set: &g.timer.slots[i].qs, beginning_of_pass_write_index: Some(0), end_of_pass_write_index: None };
        let ts_end = |i: usize| wgpu::RenderPassTimestampWrites { query_set: &g.timer.slots[i].qs, beginning_of_pass_write_index: None, end_of_pass_write_index: Some(1) };
        let push = |n: &cache::Node, fade: f32, cascade: f32| -> Push {
            let s = cache::node_size(n.level);
            let o = [n.x as f32 * s - cam[0], self.cache.y_origin - cam[1], n.z as f32 * s - cam[2], 1.0 / quant_scale(n.level)];
            Push { origin: o, info: [n.level as f32, fade, cascade, 0.0] }
        };
        let mut first_ts = tslot;
        // shadow maps
        for (ci, list) in shadow_draws.iter() {
            let ci = *ci;
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("shadow"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &g.shadow_layers[ci],
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                timestamp_writes: first_ts.take().map(ts_begin),
                occlusion_query_set: None,
            });
            rp.set_pipeline(&g.shadow);
            rp.set_bind_group(0, &g.bind, &[]);
            rp.set_index_buffer(g.index.slice(..), wgpu::IndexFormat::Uint32);
            for &(id, fade) in list {
                let n = &self.cache.nodes[id as usize];
                let Some(r) = &self.resident[id as usize] else { continue };
                rp.set_push_constants(wgpu::ShaderStages::VERTEX_FRAGMENT, 0, bytemuck::bytes_of(&push(n, fade, ci as f32)));
                if n.qo == 0 {
                    continue;
                }
                rp.set_vertex_buffer(0, r.buf.slice(..));
                rp.draw_indexed(0..n.qo * 6, 0, 0..1);
                self.stats.shadow_draws += 1;
                self.stats.shadow_quads += n.qo as u64;
            }
            // detail splats cast too (alpha-tested), so distant trees keep their shadows
            rp.set_pipeline(&g.splat_shadow);
            let no_splat_shadow = std::env::var("DV_NO_SPLAT_SHADOW").is_ok();
            for &(id, fade) in list.iter().filter(|_| !no_splat_shadow) {
                let n = &self.cache.nodes[id as usize];
                let Some(r) = &self.resident[id as usize] else { continue };
                if n.ns == 0 {
                    continue;
                }
                rp.set_push_constants(wgpu::ShaderStages::VERTEX_FRAGMENT, 0, bytemuck::bytes_of(&push(n, fade, ci as f32)));
                rp.set_vertex_buffer(0, r.buf.slice((n.qo + n.qt) as u64 * 4 * render::VERTEX_BYTES..));
                rp.draw(0..4, 0..n.ns);
                self.stats.shadow_draws += 1;
            }
        }
        // opaque G-buffer
        {
            let clear0 = wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store };
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("opaque"),
                color_attachments: &[
                    Some(wgpu::RenderPassColorAttachment { view: &g.t.albedo, resolve_target: None, ops: clear0 }),
                    Some(wgpu::RenderPassColorAttachment { view: &g.t.normal, resolve_target: None, ops: clear0 }),
                    Some(wgpu::RenderPassColorAttachment { view: &g.t.emis, resolve_target: None, ops: clear0 }),
                    Some(wgpu::RenderPassColorAttachment { view: &g.t.orm, resolve_target: None, ops: clear0 }),
                ],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &g.t.depth,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0.0), store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                timestamp_writes: first_ts.take().map(ts_begin),
                occlusion_query_set: None,
            });
            rp.set_bind_group(0, &g.bind, &[]);
            rp.set_bind_group(1, &g.bind_shadow, &[]);
            rp.set_index_buffer(g.index.slice(..), wgpu::IndexFormat::Uint32);
            rp.set_pipeline(&g.opaque);
            for &(_, id, fade) in &draws {
                let n = &self.cache.nodes[id as usize];
                let Some(r) = &self.resident[id as usize] else { continue };
                self.stats.level_mix[n.level as usize] += 1;
                if n.qo == 0 {
                    continue;
                }
                rp.set_push_constants(wgpu::ShaderStages::VERTEX_FRAGMENT, 0, bytemuck::bytes_of(&push(n, fade, 0.0)));
                rp.set_vertex_buffer(0, r.buf.slice(..));
                rp.draw_indexed(0..n.qo * 6, 0, 0..1);
                self.stats.draws += 1;
                self.stats.quads += n.qo as u64;
            }
        }
        // SSAO (half res) + blur
        if self.fx_ao {
            g.full_pass(&mut enc, "ssao", &g.t.ao, None, &g.post.ssao, &g.t.bg_ssao, None);
            g.full_pass(&mut enc, "ao blur", &g.t.ao_blur, None, &g.post.blur, &g.t.bg_blur, None);
        }
        g.full_pass(&mut enc, "composite", &g.t.hdr, None, &g.post.composite, &g.t.bg_composite, None);
        // transparent: weighted blended OIT
        let any_trans = draws.iter().any(|d| self.cache.nodes[d.1 as usize].qt > 0 || self.cache.nodes[d.1 as usize].ns > 0);
        if any_trans {
            {
                let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("oit"),
                    color_attachments: &[
                        Some(wgpu::RenderPassColorAttachment {
                            view: &g.t.accum,
                            resolve_target: None,
                            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                        }),
                        Some(wgpu::RenderPassColorAttachment {
                            view: &g.t.reveal,
                            resolve_target: None,
                            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::WHITE), store: wgpu::StoreOp::Store },
                        }),
                    ],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &g.t.depth,
                        depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });
                rp.set_bind_group(0, &g.bind, &[]);
                rp.set_bind_group(1, &g.bind_shadow, &[]);
                rp.set_index_buffer(g.index.slice(..), wgpu::IndexFormat::Uint32);
                rp.set_pipeline(&g.trans);
                for &(_, id, fade) in &draws {
                    let n = &self.cache.nodes[id as usize];
                    let Some(r) = &self.resident[id as usize] else { continue };
                    if n.qt == 0 {
                        continue;
                    }
                    rp.set_push_constants(wgpu::ShaderStages::VERTEX_FRAGMENT, 0, bytemuck::bytes_of(&push(n, fade, 0.0)));
                    rp.set_vertex_buffer(0, r.buf.slice(..));
                    rp.draw_indexed(0..n.qt * 6, (n.qo * 4) as i32, 0..1);
                    self.stats.draws += 1;
                    self.stats.quads += n.qt as u64;
                }
                rp.set_pipeline(&g.splat);
                for &(_, id, fade) in draws.iter().filter(|_| self.fx_splats) {
                    let n = &self.cache.nodes[id as usize];
                    let Some(r) = &self.resident[id as usize] else { continue };
                    if n.ns == 0 {
                        continue;
                    }
                    rp.set_push_constants(wgpu::ShaderStages::VERTEX_FRAGMENT, 0, bytemuck::bytes_of(&push(n, fade, 0.0)));
                    rp.set_vertex_buffer(0, r.buf.slice((n.qo + n.qt) as u64 * 4 * render::VERTEX_BYTES..));
                    rp.draw(0..4, 0..n.ns);
                    self.stats.draws += 1;
                    self.stats.splats += n.ns as u64;
                }
            }
            g.full_pass(&mut enc, "oit resolve", &g.t.hdr, None, &g.post.resolve, &g.t.bg_resolve, None);
        }
        // bloom: downsample chain, then add each level onto the next larger one
        if self.fx_bloom {
            for i in 0..render::BLOOM_LEVELS {
                g.full_pass(&mut enc, "bloom down", &g.t.bloom[i], None, &g.post.down, &g.t.bg_down[i], None);
            }
            for i in (0..render::BLOOM_LEVELS - 1).rev() {
                g.full_pass(&mut enc, "bloom up", &g.t.bloom[i], None, &g.post.up, &g.t.bg_up[i], None);
            }
        }
        g.full_pass(&mut enc, "tonemap", &view, Some(wgpu::Color::BLACK), &g.post.tonemap, &g.t.bg_tonemap, tslot.map(ts_end));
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
                let c = if ms > 33.4 {
                    [1.0, 0.2, 0.2, 0.9]
                } else if ms > 16.8 {
                    [1.0, 0.8, 0.2, 0.9]
                } else {
                    [0.3, 1.0, 0.4, 0.9]
                };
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
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            rp.set_pipeline(&g.overlay);
            rp.set_vertex_buffer(0, g.overlay_buf.slice(..));
            rp.draw(0..v.len() as u32, 0..1);
        }
        self.stats.pending = (self.ready.len() + self.loader.in_flight()) as u32;
        self.stats.resident_mb = self.resident_bytes as f32 / 1048576.0;
        let (p50_ms, p99_ms, fps_mean) = {
            let mut h: Vec<f32> = self.history.iter().copied().collect();
            h.sort_by(|a, b| a.total_cmp(b));
            let p = |q: f32| if h.is_empty() { 0.0 } else { h[((h.len() - 1) as f32 * q) as usize] };
            let mean = if self.history.is_empty() { 0.0 } else { self.history.iter().sum::<f32>() / self.history.len() as f32 };
            (p(0.5), p(0.99), if mean > 0.0 { 1000.0 / mean } else { 0.0 })
        };
        let mut ui_actions = ui::UiActions::default();
        if self.hud && self.args.screenshot.is_none() && self.bench.is_none() {
            let mut model = UiModel {
                fps: fps_mean,
                dt_ms: self.stats.dt_ms,
                p50_ms,
                p99_ms,
                gpu_ms: self.stats.gpu_ms,
                draws: self.stats.draws,
                triangles: self.stats.quads * 2,
                splats: self.stats.splats,
                resident_mb: self.stats.resident_mb,
                mem_budget_mb: self.args.mem_mb,
                pending: self.stats.pending,
                sun_elev: &mut self.sun.0,
                sun_azim: &mut self.sun.1,
                exposure: &mut self.args.exposure,
                px_threshold: &mut self.args.px,
                fade_duration: &mut self.args.fade,
                fx_shadows: &mut self.fx_shadows,
                fx_ao: &mut self.fx_ao,
                fx_bloom: &mut self.fx_bloom,
                fx_pbr: &mut self.fx_pbr,
                fx_splats: &mut self.fx_splats,
                lod_tint: &mut self.debug,
                vsync: &mut self.args.vsync,
                inspector_open: &mut self.inspector,
                cam_pos: self.cam.pos,
                cam_yaw_deg: self.cam.yaw.to_degrees(),
                cam_pitch_deg: self.cam.pitch.to_degrees(),
                cam_speed: self.cam.speed,
                has_pbr_atlas: self.gpu.has_pbr,
                cache: &self.cache,
            };
            let (prep, acts) = self.ui.prepare(&self.gpu.window, self.gpu.config.width, self.gpu.config.height, &mut model);
            ui_actions = acts;
            self.ui.upload_and_render(&self.gpu.device, &self.gpu.queue, &mut enc, &view, prep);
        }
        let g = &self.gpu;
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
            let buf = g.device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: (bpr * h) as u64,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            enc.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo { texture: &frame.texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(bpr), rows_per_image: Some(h) } },
                wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            );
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
        if ui_actions.vsync_changed {
            self.gpu.config.present_mode = if self.args.vsync { wgpu::PresentMode::AutoVsync } else { wgpu::PresentMode::AutoNoVsync };
            self.gpu.surface.configure(&self.gpu.device, &self.gpu.config);
        }
        if ui_actions.resume_flight {
            self.set_grab(true);
        }
        let g = &self.gpu;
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

        if self.title_at.elapsed().as_secs_f32() > 0.5 {
            self.title_at = Instant::now();
            g.window.set_title(&format!(
                "Dürer viewer | {:.1} ms (p50 {:.1}, p99 {:.1}), GPU {:.1} ms | {} draws, {:.1} M tris, {:.2} M splats, shadows {} draws {:.1} M tris, {} fading | {:.0} MB resident, {} pending | ({:.0}, {:.0}, {:.0}) speed {:.0}{}{}",
                self.stats.dt_ms,
                p50_ms,
                p99_ms,
                self.stats.gpu_ms,
                self.stats.draws,
                self.stats.quads as f64 * 2.0 / 1e6,
                self.stats.splats as f64 / 1e6,
                self.stats.shadow_draws,
                self.stats.shadow_quads as f64 * 2.0 / 1e6,
                self.stats.fading,
                self.stats.resident_mb,
                self.stats.pending,
                self.cam.pos[0],
                self.cam.pos[1],
                self.cam.pos[2],
                self.cam.speed,
                if self.debug { " | LOD tint" } else { "" },
                format_args!(" | fx{}{}{}{}", if self.fx_shadows { " shadows" } else { "" }, if self.fx_ao { " ao" } else { "" }, if self.fx_bloom { " bloom" } else { "" }, if self.fx_pbr { " pbr" } else { "" })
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
                "msplats_mean": avg(&|s| s.splats as f64 * 1e-6), "msplats_max": maxv(&|s| s.splats as f64 * 1e-6),
                "upload_mb_total": fr.iter().map(|s| s.uploaded_mb as f64).sum::<f64>(), "upload_ms_max": maxv(&|s| s.upload_ms as f64),
                "pending_max": maxv(&|s| s.pending as f64), "resident_mb_max": maxv(&|s| s.resident_mb as f64),
                "level_mix_mean": (0..9).map(|l| avg(&|s| s.level_mix[l] as f64)).collect::<Vec<_>>(),
            });
            println!(
                "  {name:5} {:5} frames  {:6.1} fps  mean {:5.2} ms  p50 {:5.2}  p95 {:5.2}  p99 {:5.2}  max {:6.2}  >16.7ms {:4}  >33ms {:3}  | GPU mean {:5.2} p99 {:5.2} max {:5.2} | CPU work mean {:4.2} max {:5.2} | cost>16.7 {} | draws {:5.0}  {:5.1} M tris  {:5.2} M splats  upload {:6.0} MB",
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
                seg["msplats_mean"].as_f64().unwrap_or(0.0),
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
        let logo = image::load_from_memory(include_bytes!("../assets/icon.png")).expect("valid Dürer PNG").into_rgba8();
        let (width, height) = logo.dimensions();
        let icon = winit::window::Icon::from_rgba(logo.into_raw(), width, height).expect("valid Dürer icon");
        let attrs =
            Window::default_attributes().with_title("Dürer viewer").with_inner_size(winit::dpi::LogicalSize::new(self.args.size.0, self.args.size.1)).with_window_icon(Some(icon));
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
        if s.hud && !s.grabbed && s.args.screenshot.is_none() && s.bench.is_none() {
            let resp = s.ui.on_window_event(&s.gpu.window, &event);
            if resp.consumed {
                return;
            }
        }
        match event {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::Resized(sz) => s.gpu.resize(sz.width, sz.height),
            WindowEvent::RedrawRequested => {
                if let Err(e) = s.frame(el) {
                    self.error = Some(e);
                    el.exit();
                }
            }
            // scripted runs (screenshot / bench) ignore input, so they are reproducible
            WindowEvent::KeyboardInput { .. } | WindowEvent::MouseInput { .. } | WindowEvent::MouseWheel { .. } if s.args.screenshot.is_some() || s.bench.is_some() => {}
            WindowEvent::KeyboardInput { event, .. } => {
                if let PhysicalKey::Code(k) = event.physical_key {
                    if event.state == ElementState::Pressed {
                        let ui_kbd = s.hud && s.inspector && s.ui.wants_keyboard();
                        if !s.keys.contains(&k) {
                            match k {
                                KeyCode::Escape => {
                                    if s.grabbed {
                                        s.set_grab(false);
                                        s.inspector = true;
                                        s.hud = true;
                                    } else {
                                        el.exit();
                                    }
                                }
                                KeyCode::Tab => {
                                    s.inspector = !s.inspector;
                                    if s.inspector {
                                        s.hud = true;
                                        s.set_grab(false);
                                    } else {
                                        s.set_grab(true);
                                    }
                                }
                                KeyCode::F1 => {
                                    s.hud = !s.hud;
                                    if !s.hud {
                                        s.inspector = false;
                                    }
                                }
                                _ if ui_kbd => {}
                                KeyCode::F2 => s.shot_req = true,
                                KeyCode::F3 => s.debug = !s.debug,
                                KeyCode::F4 => s.fx_shadows = !s.fx_shadows,
                                KeyCode::F6 => s.fx_ao = !s.fx_ao,
                                KeyCode::F7 => s.fx_bloom = !s.fx_bloom,
                                KeyCode::F8 => s.fx_pbr = !s.fx_pbr,
                                KeyCode::BracketLeft | KeyCode::BracketRight => {
                                    let d = if k == KeyCode::BracketLeft { -5.0 } else { 5.0 };
                                    if s.keys.contains(&KeyCode::ShiftLeft) || s.keys.contains(&KeyCode::ShiftRight) {
                                        s.sun.1 = (s.sun.1 + d).rem_euclid(360.0);
                                    } else {
                                        s.sun.0 = (s.sun.0 + d).clamp(5.0, 90.0);
                                    }
                                    println!("sun: elevation {:.0}, azimuth {:.0}", s.sun.0, s.sun.1);
                                }
                                KeyCode::ControlLeft | KeyCode::ControlRight => s.sprint = true,
                                KeyCode::KeyW => {
                                    let now = Instant::now();
                                    if s.last_w.is_some_and(|t| now.duration_since(t).as_secs_f32() < DOUBLE_TAP) {
                                        s.sprint = true;
                                    }
                                    s.last_w = Some(now);
                                }
                                KeyCode::KeyP => println!(
                                    "--pos {:.1},{:.1},{:.1} --look {:.1},{:.1}",
                                    s.cam.pos[0],
                                    s.cam.pos[1],
                                    s.cam.pos[2],
                                    s.cam.yaw.to_degrees(),
                                    s.cam.pitch.to_degrees()
                                ),
                                KeyCode::KeyV => {
                                    s.args.vsync = !s.args.vsync;
                                    s.gpu.config.present_mode = if s.args.vsync { wgpu::PresentMode::AutoVsync } else { wgpu::PresentMode::AutoNoVsync };
                                    s.gpu.surface.configure(&s.gpu.device, &s.gpu.config);
                                }
                                _ => {}
                            }
                        }
                        if !ui_kbd {
                            s.keys.insert(k);
                        }
                    } else {
                        s.keys.remove(&k);
                    }
                }
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. }
                if !s.grabbed && s.bench.is_none() && !(s.hud && s.inspector && s.ui.wants_pointer()) =>
            {
                s.inspector = false;
                s.set_grab(true);
            }
            WindowEvent::MouseInput { state, button: MouseButton::Right, .. } if !(s.hud && s.inspector && s.ui.wants_pointer()) => s.looking = state == ElementState::Pressed,
            WindowEvent::MouseWheel { delta, .. } if !(s.hud && s.inspector && s.ui.wants_pointer()) => {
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
        if let DeviceEvent::MouseMotion { delta } = event
            && (s.looking || s.grabbed)
            && s.bench.is_none()
            && s.args.screenshot.is_none()
        {
            s.cam.yaw += delta.0 as f32 * 0.003;
            s.cam.pitch = (s.cam.pitch - delta.1 as f32 * 0.003).clamp(-1.55, 1.55);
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
