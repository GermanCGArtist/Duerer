//! Viewer cache reading: manifest, node tree, texture atlas, background loader threads.

use anyhow::{bail, Context, Result};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::{mpsc, Arc, Condvar, Mutex};

pub const TILE_LEVELS: u32 = 4; // levels 0..3 share the 128-block tile footprint

pub fn node_size(level: u32) -> f32 {
    if level <= 3 {
        128.0
    } else {
        (128u32 << (level - 3)) as f32
    }
}
pub fn cell_size(level: u32) -> f32 {
    (1u32 << level) as f32
}
pub fn quant_scale(level: u32) -> f32 {
    (32768.0 / node_size(level)).min(128.0)
}

#[derive(Clone, Copy)]
pub struct Blob {
    pub file: u32,
    pub off: u64,
    pub len: u32,
    pub raw: u32,
}

pub struct Node {
    pub level: u32,
    pub x: i32,
    pub z: i32,
    pub lo: [f32; 3],
    pub hi: [f32; 3],
    pub qo: u32,
    pub qt: u32,
    /// Gaussian splats after the quads (`--lod-splats` caches; 44 bytes each)
    pub ns: u32,
    pub blob: Option<Blob>,
    pub children: Vec<u32>,
    pub parent: u32,
}

pub struct Material {
    pub kind: u32,
    pub emit: f32,
    pub color: [f32; 3],
}

pub struct Cache {
    pub nodes: Vec<Node>,
    pub roots: Vec<u32>,
    pub materials: Vec<Material>,
    pub files: Vec<File>,
    pub max_level: u32,
    pub y_origin: f32,
    pub info: String,
    pub max_quads: u32,
    pub extent: ([f32; 3], [f32; 3]),
}

impl Cache {
    pub fn open(dir: &Path) -> Result<Cache> {
        let dir = if dir.join("manifest.json").exists() { dir.to_path_buf() } else { dir.join("viewer_cache") };
        let text = std::fs::read_to_string(dir.join("manifest.json")).with_context(|| format!("no manifest.json in {}", dir.display()))?;
        let m: serde_json::Value = serde_json::from_str(&text)?;
        let max_level = m["max_level"].as_u64().unwrap_or(8) as u32;
        let y_origin = m["y_origin"].as_f64().unwrap_or(-128.0) as f32;
        let files = m["files"].as_array().context("files")?.iter().map(|f| File::open(dir.join(f.as_str().unwrap_or("")))).collect::<std::io::Result<Vec<_>>>()?;
        let materials = m["materials"]
            .as_array()
            .context("materials")?
            .iter()
            .map(|v| {
                let f = |i: usize| v[i].as_f64().unwrap_or(0.0) as f32;
                Material { kind: f(0) as u32, emit: f(1), color: [f(2), f(3), f(4)] }
            })
            .collect();
        // node rows: level, x, z, y0, y1, qo, qt, file, off, len, raw[, ns]
        let mut map: HashMap<(u32, i32, i32), u32> = HashMap::new();
        let mut nodes: Vec<Node> = Vec::new();
        let mut get = |nodes: &mut Vec<Node>, level: u32, x: i32, z: i32| -> u32 {
            *map.entry((level, x, z)).or_insert_with(|| {
                let s = node_size(level);
                nodes.push(Node {
                    level,
                    x,
                    z,
                    lo: [x as f32 * s, f32::MAX, z as f32 * s],
                    hi: [(x + 1) as f32 * s, f32::MIN, (z + 1) as f32 * s],
                    qo: 0,
                    qt: 0,
                    ns: 0,
                    blob: None,
                    children: Vec::new(),
                    parent: u32::MAX,
                });
                nodes.len() as u32 - 1
            })
        };
        let rows = m["nodes"].as_array().context("nodes")?;
        let mut tiles: HashSet<(i32, i32)> = HashSet::new();
        for r in rows {
            let g = |i: usize| r[i].as_f64().unwrap_or(0.0);
            let level = g(0) as u32;
            let (x, z) = (g(1) as i32, g(2) as i32);
            let id = get(&mut nodes, level, x, z) as usize;
            let n = &mut nodes[id];
            n.lo[1] = g(3) as f32;
            n.hi[1] = g(4) as f32;
            n.qo = g(5) as u32;
            n.qt = g(6) as u32;
            n.ns = if r.as_array().map_or(0, |a| a.len()) > 11 { g(11) as u32 } else { 0 };
            n.blob = Some(Blob { file: g(7) as u32, off: g(8) as u64, len: g(9) as u32, raw: g(10) as u32 });
            if level < TILE_LEVELS {
                tiles.insert((x, z));
            }
        }
        if tiles.is_empty() {
            bail!("cache has no tiles");
        }
        // every tile exists at levels 0..3 (empty where a level has no geometry), plus all ancestors
        let mut tiles: Vec<(i32, i32)> = tiles.into_iter().collect();
        tiles.sort();
        for &(tx, tz) in &tiles {
            let mut child = get(&mut nodes, 0, tx, tz);
            for level in 1..=max_level {
                let (x, z) = if level < TILE_LEVELS { (tx, tz) } else { (tx >> (level - 3), tz >> (level - 3)) };
                let p = get(&mut nodes, level, x, z);
                if !nodes[p as usize].children.contains(&child) {
                    nodes[p as usize].children.push(child);
                    nodes[child as usize].parent = p;
                }
                child = p;
            }
        }
        // y bounds: union with children (bottom-up by level)
        let mut order: Vec<usize> = (0..nodes.len()).collect();
        order.sort_by_key(|&i| nodes[i].level);
        for &i in &order {
            let ch = nodes[i].children.clone();
            for c in ch {
                let (lo, hi) = (nodes[c as usize].lo[1], nodes[c as usize].hi[1]);
                let n = &mut nodes[i];
                n.lo[1] = n.lo[1].min(lo);
                n.hi[1] = n.hi[1].max(hi);
            }
        }
        for n in &mut nodes {
            if n.lo[1] > n.hi[1] {
                n.lo[1] = 0.0;
                n.hi[1] = 0.0;
            }
        }
        let roots: Vec<u32> = (0..nodes.len() as u32).filter(|&i| nodes[i as usize].level == max_level).collect();
        let max_quads = nodes.iter().map(|n| n.qo.max(n.qt)).max().unwrap_or(0);
        let mut lo = [f32::MAX; 3];
        let mut hi = [f32::MIN; 3];
        for &r in &roots {
            for i in 0..3 {
                lo[i] = lo[i].min(nodes[r as usize].lo[i]);
                hi[i] = hi[i].max(nodes[r as usize].hi[i]);
            }
        }
        // x/z extent from the tiles (roots are much larger than the world)
        lo[0] = tiles.iter().map(|t| t.0).min().unwrap() as f32 * 128.0;
        hi[0] = (tiles.iter().map(|t| t.0).max().unwrap() + 1) as f32 * 128.0;
        lo[2] = tiles.iter().map(|t| t.1).min().unwrap() as f32 * 128.0;
        hi[2] = (tiles.iter().map(|t| t.1).max().unwrap() + 1) as f32 * 128.0;
        Ok(Cache { nodes, roots, materials, files, max_level, y_origin, info: m["info"].as_str().unwrap_or("").to_string(), max_quads, extent: (lo, hi) })
    }

    /// Read and decompress one node (blocking; used by loader threads and at startup).
    pub fn read(&self, id: u32) -> Result<Vec<u8>> {
        let Some(b) = self.nodes[id as usize].blob else { return Ok(Vec::new()) };
        let mut buf = vec![0u8; b.len as usize];
        self.files[b.file as usize].read_exact_at(&mut buf, b.off)?;
        let raw = lz4_flex::decompress_size_prepended(&buf)?;
        if raw.len() != b.raw as usize {
            bail!("node {id}: size mismatch");
        }
        Ok(raw)
    }
}

/// Texture atlas as stored by the exporter.
pub struct Atlas {
    pub tile: u32,
    pub per_row: u32,
    pub pages: u32,
    pub mips: u32,
    /// per mip: all layers (albedo pages then emission pages)
    pub levels: Vec<Vec<u8>>,
}

pub fn read_atlas(dir: &Path) -> Result<Atlas> {
    let dir = if dir.join("atlas.bin").exists() { dir.to_path_buf() } else { dir.join("viewer_cache") };
    let d = std::fs::read(dir.join("atlas.bin"))?;
    if &d[0..4] != b"DVAT" {
        bail!("bad atlas");
    }
    let u = |i: usize| u32::from_le_bytes(d[4 + i * 4..8 + i * 4].try_into().unwrap());
    let (tile, per_row, pages, mips) = (u(0), u(1), u(2), u(3));
    let mut off = 24usize;
    let mut levels = Vec::new();
    for m in 0..mips {
        let ps = (tile * per_row) >> m;
        let n = (ps * ps * 4 * pages * 2) as usize;
        levels.push(d[off..off + n].to_vec());
        off += n;
    }
    Ok(Atlas { tile, per_row, pages, mips, levels })
}

/// Background loading: the render thread publishes the wanted set every frame (priority, node),
/// workers take the most important one, read + decompress it and send it back.
/// A node read, decompressed and copied into a GPU buffer on a loader thread.
pub struct Loaded {
    pub buf: Option<wgpu::Buffer>,
    pub bytes: u64,
}

pub fn make_buffer(device: &wgpu::Device, data: &[u8]) -> Loaded {
    use wgpu::util::DeviceExt;
    let buf = (!data.is_empty()).then(|| device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: None, contents: data, usage: wgpu::BufferUsages::VERTEX }));
    Loaded { buf, bytes: data.len() as u64 }
}

pub struct Loader {
    shared: Arc<(Mutex<Queue>, Condvar)>,
    pub rx: mpsc::Receiver<(u32, Result<Loaded>)>,
}

#[derive(Default)]
struct Queue {
    wanted: Vec<(f32, u32)>,
    busy: HashSet<u32>,
    stop: bool,
}

impl Loader {
    pub fn new(cache: Arc<Cache>, device: Arc<wgpu::Device>, threads: usize) -> Loader {
        let shared = Arc::new((Mutex::new(Queue::default()), Condvar::new()));
        let (tx, rx) = mpsc::channel();
        for _ in 0..threads {
            let (shared, tx, cache, device) = (shared.clone(), tx.clone(), cache.clone(), device.clone());
            std::thread::spawn(move || loop {
                let id = {
                    let (m, cv) = &*shared;
                    let mut q = m.lock().unwrap();
                    loop {
                        if q.stop {
                            return;
                        }
                        if let Some(best) = q.wanted.iter().enumerate().max_by(|a, b| a.1 .0.total_cmp(&b.1 .0)).map(|(i, _)| i) {
                            let (_, id) = q.wanted.swap_remove(best);
                            q.busy.insert(id);
                            break id;
                        }
                        q = cv.wait(q).unwrap();
                    }
                };
                let r = cache.read(id).map(|d| make_buffer(&device, &d));
                if tx.send((id, r)).is_err() {
                    return;
                }
            });
        }
        Loader { shared, rx }
    }

    /// Replace the wanted set (nodes already being loaded are skipped).
    pub fn request(&self, mut wanted: Vec<(f32, u32)>) {
        let (m, cv) = &*self.shared;
        let mut q = m.lock().unwrap();
        wanted.retain(|w| !q.busy.contains(&w.1));
        q.wanted = wanted;
        if !q.wanted.is_empty() {
            cv.notify_all();
        }
    }

    pub fn done(&self, id: u32) {
        self.shared.0.lock().unwrap().busy.remove(&id);
    }

    pub fn in_flight(&self) -> usize {
        let q = self.shared.0.lock().unwrap();
        q.busy.len() + q.wanted.len()
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        let (m, cv) = &*self.shared;
        m.lock().unwrap().stop = true;
        cv.notify_all();
    }
}
