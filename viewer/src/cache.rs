//! Viewer cache reading: manifest, node tree, texture atlas, background loader threads.

use anyhow::{Context, Result, bail};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, mpsc};

/// Cross-platform positional read without mutating the file cursor.
pub fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.read_exact_at(buf, offset)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        let mut slice = buf;
        let mut off = offset;
        while !slice.is_empty() {
            match file.seek_read(slice, off) {
                Ok(0) => {
                    return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "failed to fill whole buffer"));
                }
                Ok(n) => {
                    slice = &mut slice[n..];
                    off += n as u64;
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    {
        use std::io::{Read, Seek, SeekFrom};
        let _ = (file, buf, offset);
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "read_exact_at unsupported on this platform"))
    }
}

pub const TILE_LEVELS: u32 = 4; // levels 0..3 share the 128-block tile footprint

pub fn node_size(level: u32) -> f32 {
    if level <= 3 { 128.0 } else { (128u32 << (level - 3)) as f32 }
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PipelineInfo {
    pub producer: String,
    pub producer_version: String,
    pub mc_version: String,
    pub source_kind: String,
}

pub struct Cache {
    pub dir: PathBuf,
    pub version: u32,
    pub pbr_atlas: Option<String>,
    pub pipeline: Option<PipelineInfo>,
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
        let version = m["version"].as_u64().unwrap_or(1) as u32;
        let pbr_atlas = m["pbr_atlas"].as_str().map(str::to_string);
        let pipeline = m.get("pipeline").and_then(|p| p.as_object()).map(|p| PipelineInfo {
            producer: p.get("producer").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            producer_version: p.get("producer_version").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            mc_version: p.get("mc_version").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            source_kind: p.get("source_kind").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        });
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
        Ok(Cache {
            dir,
            version,
            pbr_atlas,
            pipeline,
            nodes,
            roots,
            materials,
            files,
            max_level,
            y_origin,
            info: m["info"].as_str().unwrap_or("").to_string(),
            max_quads,
            extent: (lo, hi),
        })
    }

    /// Read and decompress one node (blocking; used by loader threads and at startup).
    pub fn read(&self, id: u32) -> Result<Vec<u8>> {
        let Some(b) = self.nodes[id as usize].blob else { return Ok(Vec::new()) };
        let mut buf = vec![0u8; b.len as usize];
        read_exact_at(&self.files[b.file as usize], &mut buf, b.off)?;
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
    /// per mip: all layers (albedo/normal+AO pages then emission/ORM pages)
    pub levels: Vec<Vec<u8>>,
}

fn resolve_cache_dir(dir: &Path) -> PathBuf {
    if dir.join("manifest.json").exists() || dir.join("atlas.bin").exists() || dir.join("atlas_pbr.bin").exists() { dir.to_path_buf() } else { dir.join("viewer_cache") }
}

fn parse_atlas(d: &[u8]) -> Result<Atlas> {
    let (tile, per_row, pages, mips, mut off) = if d.len() >= 24 && &d[0..4] == b"DVAT" {
        let u = |i: usize| u32::from_le_bytes(d[4 + i * 4..8 + i * 4].try_into().unwrap());
        (u(0), u(1), u(2), u(3), 24usize)
    } else if d.len() >= 16 && &d[0..4] != b"DVAT" {
        let u = |i: usize| u32::from_le_bytes(d[i * 4..4 + i * 4].try_into().unwrap());
        (u(0), u(1), u(2), u(3), 16usize)
    } else {
        bail!("bad atlas header");
    };
    let mut levels = Vec::with_capacity(mips as usize);
    for m in 0..mips {
        let ps = (tile * per_row) >> m;
        let n = (ps * ps * 4 * pages * 2) as usize;
        if off + n > d.len() {
            bail!("truncated atlas at mip {m}: need {} bytes, have {}", off + n, d.len());
        }
        levels.push(d[off..off + n].to_vec());
        off += n;
    }
    Ok(Atlas { tile, per_row, pages, mips, levels })
}

pub fn read_atlas(dir: &Path) -> Result<Atlas> {
    let dir = resolve_cache_dir(dir);
    let d = std::fs::read(dir.join("atlas.bin")).with_context(|| format!("failed to read atlas.bin in {}", dir.display()))?;
    if d.len() < 4 || &d[0..4] != b"DVAT" {
        bail!("bad atlas");
    }
    parse_atlas(&d)
}

/// Reads the optional LabPBR atlas (`atlas_pbr.bin`, or the filename specified by
/// `manifest.json["pbr_atlas"]`). Returns `Ok(None)` for v0.5.x / non-PBR caches.
pub fn read_pbr_atlas(dir: &Path) -> Result<Option<Atlas>> {
    let dir = resolve_cache_dir(dir);
    let manifest_pbr = std::fs::read_to_string(dir.join("manifest.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|m| m["pbr_atlas"].as_str().map(str::to_string));
    let path = match manifest_pbr {
        Some(rel) => dir.join(rel),
        None => dir.join("atlas_pbr.bin"),
    };
    if !path.exists() {
        return Ok(None);
    }
    let d = std::fs::read(&path).with_context(|| format!("failed to read PBR atlas {}", path.display()))?;
    parse_atlas(&d).map(Some)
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
            std::thread::spawn(move || {
                loop {
                    let id = {
                        let (m, cv) = &*shared;
                        let mut q = m.lock().unwrap();
                        loop {
                            if q.stop {
                                return;
                            }
                            if let Some(best) = q.wanted.iter().enumerate().max_by(|a, b| a.1.0.total_cmp(&b.1.0)).map(|(i, _)| i) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let unique =
                format!("duerer_viewer_test_{}_{}_{}", name, std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
            let p = std::env::temp_dir().join(unique);
            std::fs::create_dir_all(&p).unwrap();
            TempDir(p)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write_dvat(path: &Path, tile: u32, per_row: u32, pages: u32, mips: u32, fill0: [u8; 4], fill1: [u8; 4]) {
        let mut data = Vec::new();
        data.extend_from_slice(b"DVAT");
        for v in [tile, per_row, pages, mips, 1u32] {
            data.extend_from_slice(&v.to_le_bytes());
        }
        for m in 0..mips {
            let ps = (tile * per_row) >> m;
            let texels = (ps * ps) as usize;
            for layer in 0..(pages * 2) {
                let px = if layer < pages { fill0 } else { fill1 };
                for _ in 0..texels {
                    data.extend_from_slice(&px);
                }
            }
        }
        std::fs::write(path, data).unwrap();
    }

    #[test]
    fn test_read_exact_at() {
        let dir = TempDir::new("read_exact_at");
        let path = dir.0.join("data.bin");
        let payload: Vec<u8> = (0u32..4096).map(|i| (i * 31 % 251) as u8).collect();
        std::fs::write(&path, &payload).unwrap();

        let file = File::open(&path).unwrap();
        let mut buf = [0u8; 257];
        read_exact_at(&file, &mut buf, 1003).unwrap();
        assert_eq!(&buf[..], &payload[1003..1003 + 257]);

        let mut eof_buf = [0u8; 16];
        let err = read_exact_at(&file, &mut eof_buf, payload.len() as u64 - 4).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn test_manifest_v1_and_v2_and_pbr_atlas() {
        let dir = TempDir::new("manifest");
        let mut f = File::create(dir.0.join("tiles.bin")).unwrap();
        let blob_raw = vec![1u8; 40];
        let blob_comp = lz4_flex::compress_prepend_size(&blob_raw);
        f.write_all(&blob_comp).unwrap();

        // v1 (v0.5.x style without version/pbr_atlas/pipeline)
        let v1_json = serde_json::json!({
            "info": "legacy world",
            "max_level": 4,
            "y_origin": -64.0,
            "files": ["tiles.bin"],
            "materials": [[0, 0.0, 0.5, 0.5, 0.5]],
            "nodes": [[0, 0, 0, 0.0, 16.0, 1, 0, 0, 0, blob_comp.len(), blob_raw.len()]]
        });
        std::fs::write(dir.0.join("manifest.json"), v1_json.to_string()).unwrap();

        let c1 = Cache::open(&dir.0).unwrap();
        assert_eq!(c1.version, 1);
        assert_eq!(c1.pbr_atlas, None);
        assert_eq!(c1.pipeline, None);
        assert!(read_pbr_atlas(&dir.0).unwrap().is_none());
        assert_eq!(c1.read(0).unwrap(), blob_raw);

        // v2 with pbr_atlas + pipeline
        let v2_json = serde_json::json!({
            "version": 2,
            "pbr_atlas": "atlas_pbr.bin",
            "pipeline": {
                "producer": "duerer",
                "producer_version": "0.6.0",
                "mc_version": "26.3",
                "source_kind": "litematic"
            },
            "info": "v2 world",
            "max_level": 4,
            "y_origin": -128.0,
            "files": ["tiles.bin"],
            "materials": [[0, 0.0, 0.5, 0.5, 0.5]],
            "nodes": [[0, 0, 0, 0.0, 16.0, 1, 0, 0, 0, blob_comp.len(), blob_raw.len()]]
        });
        std::fs::write(dir.0.join("manifest.json"), v2_json.to_string()).unwrap();
        write_dvat(&dir.0.join("atlas_pbr.bin"), 4, 2, 1, 2, [128, 128, 255, 255], [255, 230, 0, 255]);

        let c2 = Cache::open(&dir.0).unwrap();
        assert_eq!(c2.version, 2);
        assert_eq!(c2.pbr_atlas.as_deref(), Some("atlas_pbr.bin"));
        assert_eq!(c2.pipeline, Some(PipelineInfo { producer: "duerer".into(), producer_version: "0.6.0".into(), mc_version: "26.3".into(), source_kind: "litematic".into() }));
        let pbr = read_pbr_atlas(&dir.0).unwrap().expect("pbr atlas should load");
        assert_eq!((pbr.tile, pbr.per_row, pbr.pages, pbr.mips), (4, 2, 1, 2));
        assert_eq!(pbr.levels.len(), 2);
        assert_eq!(&pbr.levels[0][0..4], &[128, 128, 255, 255]);
        let layer1_off = 8 * 8 * 4;
        assert_eq!(&pbr.levels[0][layer1_off..layer1_off + 4], &[255, 230, 0, 255]);
    }
}
