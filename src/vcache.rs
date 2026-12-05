//! Viewer cache (`--viewer-cache`): GPU-ready meshes for the real-time viewer (`viewer/` crate).
//!
//! Layout of `<out>/viewer_cache/`:
//!   * `manifest.json`   levels, files, materials and one row per node
//!   * `tiles/r.X.Z.bin` blobs of every tile of region X,Z at levels 0..3 (full, lod1..3; 128 blocks)
//!   * `coarse.bin`      blobs of the coarse levels 4..=MAX_LEVEL (node = 16x16 cells of 16..256 blocks)
//!   * `atlas.bin`       block textures as 16 px tiles in 1024 px pages, 5 mip levels; albedo pages
//!     followed by emission pages (tile index = material id)
//!
//! A blob is one LZ4 block (`lz4_flex::compress_prepend_size`) of `qo + qt` quads x 4 vertices:
//! opaque/cutout quads first, then translucent/water quads. Vertex (20 bytes):
//!   u16 x3 position, quantised: world = origin + q / scale (origin = node x0, -128, z0;
//!          scale = min(128, 32768 / node size)), u16 material id,
//!   i8 x4 normal (snorm, w = 0), f32 x2 uv (one texture repeat per block, USD convention v up).
//!
//! With `--lod-splats` a blob of levels 1..=MAX_LEVEL is followed by `ns` Gaussian splats of the
//! detail blocks (manifest row gets a 12th column `ns`; without splats the cache is unchanged).
//! Splat record (44 bytes): f32 x3 position relative to the node origin (x0, -128, z0), i16 x4
//! rotation quaternion (w, x, y, z; snorm), f32 x3 standard deviations, u8 x4 unlit albedo rgb +
//! opacity, u8 x8 facing weights (+x, -x, +y, -y, +z, -z, 0, 0). Levels 1..3 take the splats of
//! `splat::build`; coarse levels merge the level-3 splats per cell by Gaussian moment matching
//! (`splat::Moments`).
//!
//! Coarse levels re-voxelise the level below: every coarse cell merges 2x2x2 cells (the lod3 cells
//! of each chunk, then each coarse level) with the same rules as `lod.rs` (volume >= 3/8, half the
//! side covered = wall, water surface, representative = most common top material of the top layer).

use crate::greedy::{Greedy, merge_info};
use crate::mesh::MeshBuf;
use crate::model::{Dir, face_corners};
use crate::splat::{Moments, Splats};
use crate::textures::{MatKind, Material};
use anyhow::{Context, Result};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const MAX_LEVEL: u32 = 8;
/// Level 3 (lod3) tile = 128 blocks; coarse level L node = 128 << (L - 3) blocks.
pub fn node_size(level: u32) -> i32 {
    if level <= 3 { 128 } else { 128 << (level - 3) }
}
pub fn cell_size(level: u32) -> i32 {
    1 << level
}
pub const Y_ORIGIN: f32 = -128.0;
pub fn quant_scale(level: u32) -> f32 {
    (32768.0 / node_size(level) as f32).min(128.0)
}

/// One cell of the coarse voxel hierarchy.
#[derive(Clone, Copy, Debug, Default)]
pub struct VCell {
    /// 0 air, 1 solid, 2 fluid
    pub class: u8,
    pub opaque: bool,
    /// air reachable from the sky / non-air cell with a visible block (cave culling)
    pub vis: bool,
    /// materials: up, sides, down (fluid: all the same); u16::MAX = none
    pub mats: [u16; 3],
    /// fluid cells: world y of the water surface
    pub fluid_top: f32,
}

const AIR_VIS: VCell = VCell { class: 0, opaque: false, vis: true, mats: [u16::MAX; 3], fluid_top: 0.0 };

/// A column of cells at one level: world y of cell 0 and the cells bottom-up.
#[derive(Clone)]
pub struct Col {
    pub y0: i32,
    pub cells: Vec<VCell>,
}

impl Col {
    fn get(&self, y: i32, c: i32) -> Option<VCell> {
        let i = (y - self.y0).div_euclid(c);
        (i >= 0 && (i as usize) < self.cells.len()).then(|| self.cells[i as usize])
    }
    fn top(&self) -> i32 {
        self.cells.iter().rposition(|c| c.class != 0).map(|i| i as i32).unwrap_or(-1)
    }
}

fn is_transparent(k: MatKind) -> bool {
    matches!(k, MatKind::Translucent | MatKind::Water)
}

/// Merge the up to 8 sub cells (x, y, z in 0..2) of a coarse cell.
fn merge(subs: &[(VCell, u32, u32, u32)]) -> VCell {
    if subs.is_empty() {
        return AIR_VIS;
    }
    let total = subs.len() as i32;
    let vis = subs.iter().any(|s| s.0.vis);
    let (mut solid, mut fluid) = (0i32, 0i32);
    let (mut proj_x, mut proj_z, mut fcols) = (0u32, 0u32, 0u32);
    let (mut top_fluid, mut top_solid) = (-1i32, -1i32);
    let mut fl: Option<VCell> = None;
    for &(c, x, y, z) in subs {
        match c.class {
            2 => {
                fluid += 1;
                fcols |= 1 << (z * 2 + x);
                top_fluid = top_fluid.max(y as i32);
                if fl.is_none_or(|f| c.fluid_top > f.fluid_top) {
                    fl = Some(c);
                }
            }
            1 => {
                solid += 1;
                proj_x |= 1 << (y * 2 + z);
                proj_z |= 1 << (y * 2 + x);
                top_solid = top_solid.max(y as i32);
            }
            _ => {}
        }
    }
    let water = fcols.count_ones() * 2 >= 4 && top_fluid >= top_solid;
    let volume = (solid + fluid) * 8 >= total * 3;
    let wall = proj_x.count_ones() * 2 >= 4 || proj_z.count_ones() * 2 >= 4;
    if let Some(f) = fl
        && (water || (volume && solid == 0))
    {
        return VCell { vis, ..f };
    }
    if !(volume || wall) || solid == 0 {
        return VCell { vis, ..AIR_VIS };
    }
    // most common top material of the top solid layer (first in scan order on ties)
    let top: Vec<VCell> = subs.iter().filter(|s| s.0.class == 1 && s.2 as i32 == top_solid).map(|s| s.0).collect();
    let mut best = (top[0], 0usize);
    for (i, c) in top.iter().enumerate() {
        if top[..i].iter().any(|t| t.mats[0] == c.mats[0]) {
            continue;
        }
        let n = top.iter().filter(|t| t.mats[0] == c.mats[0]).count();
        if n > best.1 {
            best = (*c, n);
        }
    }
    VCell { vis, ..best.0 }
}

/// Merge 2x2 child columns (cell size c, index [z][x], None = missing) into one column of 2c.
fn merge_cols(ch: [[Option<&Col>; 2]; 2], c: i32) -> Option<Col> {
    let present: Vec<&Col> = ch.iter().flatten().flatten().copied().collect();
    if present.is_empty() {
        return None;
    }
    let lo = present.iter().map(|k| k.y0).min().unwrap();
    let hi = present.iter().map(|k| k.y0 + k.cells.len() as i32 * c).max().unwrap();
    let y0 = lo.div_euclid(2 * c) * 2 * c;
    let n = (hi - y0 + 2 * c - 1) / (2 * c);
    let mut cells = Vec::with_capacity(n as usize);
    let mut subs = Vec::with_capacity(8);
    for i in 0..n {
        let y = y0 + i * 2 * c;
        subs.clear();
        for sz in 0..2u32 {
            for sx in 0..2u32 {
                let Some(col) = ch[sz as usize][sx as usize] else { continue };
                for sy in 0..2u32 {
                    // above a column's top: open air
                    let v = col.get(y + sy as i32 * c, c).unwrap_or(if y + (sy as i32) * c >= col.y0 { AIR_VIS } else { VCell { class: 1, opaque: true, vis: false, ..AIR_VIS } });
                    subs.push((v, sx, sy, sz));
                }
            }
        }
        cells.push(merge(&subs));
    }
    // drop air above the terrain
    while cells.len() > 1 && cells.last().is_some_and(|c| c.class == 0) {
        cells.pop();
    }
    Some(Col { y0, cells })
}

/// GPU vertex as stored in the cache.
#[derive(Clone, Copy)]
struct Vtx {
    p: [u16; 3],
    mat: u16,
    n: [i8; 4],
    uv: [f32; 2],
}

fn push_vtx(out: &mut Vec<u8>, v: &Vtx) {
    for c in v.p {
        out.extend_from_slice(&c.to_le_bytes());
    }
    out.extend_from_slice(&v.mat.to_le_bytes());
    out.extend(v.n.iter().map(|&b| b as u8));
    for c in v.uv {
        out.extend_from_slice(&c.to_le_bytes());
    }
}

/// Encoded node: compressed bytes, quad counts and y extent.
pub struct Blob {
    pub level: u32,
    pub x: i32,
    pub z: i32,
    pub data: Vec<u8>,
    pub raw: usize,
    pub qo: u32,
    pub qt: u32,
    pub ns: u32,
    pub y0: f32,
    pub y1: f32,
}

pub const SPLAT_BYTES: usize = 44;

fn push_splat(out: &mut Vec<u8>, s: &Splats, i: usize, p: [f32; 3]) {
    for c in p {
        out.extend_from_slice(&c.to_le_bytes());
    }
    for c in s.rot[i] {
        out.extend_from_slice(&((c.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes());
    }
    for c in s.scale[i] {
        out.extend_from_slice(&c.to_le_bytes());
    }
    let u8c = |x: f32| (x.clamp(0.0, 1.0) * 255.0).round() as u8;
    let a = s.albedo[i];
    out.extend_from_slice(&[u8c(a[0]), u8c(a[1]), u8c(a[2]), u8c(s.opacity[i])]);
    let d = s.dirw[i];
    out.extend_from_slice(&[u8c(d[0]), u8c(d[1]), u8c(d[2]), u8c(d[3]), u8c(d[4]), u8c(d[5]), 0, 0]);
}

/// Encode meshes (positions relative to the node origin x0/z0, world y) of one node.
/// `parts`: meshes with an offset each (chunk meshes inside a tile).
/// `splats`: Gaussians with an offset each (same frame as the meshes), appended after the quads.
pub fn encode(level: u32, x: i32, z: i32, parts: &[(&BTreeMap<u32, MeshBuf>, [f32; 3])], splats: &[(&Splats, [f32; 3])], mats: &[Material]) -> Option<Blob> {
    let s = quant_scale(level);
    let mut opaque = Vec::new();
    let mut trans = Vec::new();
    let (mut qo, mut qt) = (0u32, 0u32);
    let (mut y0, mut y1) = (f32::MAX, f32::MIN);
    let lim = 65535.0;
    for (ms, off) in parts {
        for (&mid, m) in ms.iter() {
            let tr = is_transparent(mats[mid as usize].kind);
            let mat = mid.min(65534) as u16;
            for q in 0..m.quads {
                let nv = m.normals[m.ni[q] as usize];
                let n = [(nv[0] * 127.0).round() as i8, (nv[1] * 127.0).round() as i8, (nv[2] * 127.0).round() as i8, 0];
                let buf = if tr { &mut trans } else { &mut opaque };
                for i in 0..4 {
                    let p = m.points[m.fvi[q * 4 + i] as usize];
                    let w = [p[0] + off[0], p[1] + off[1], p[2] + off[2]];
                    y0 = y0.min(w[1]);
                    y1 = y1.max(w[1]);
                    let qp = [(w[0] * s).round().clamp(0.0, lim) as u16, ((w[1] - Y_ORIGIN) * s).round().clamp(0.0, lim) as u16, (w[2] * s).round().clamp(0.0, lim) as u16];
                    push_vtx(buf, &Vtx { p: qp, mat, n, uv: m.st[m.sti[q * 4 + i] as usize] });
                }
                if tr {
                    qt += 1;
                } else {
                    qo += 1;
                }
            }
        }
    }
    let mut ns = 0u32;
    let mut sb = Vec::new();
    for (sp, off) in splats {
        for i in 0..sp.len() {
            let w = [sp.pos[i][0] + off[0], sp.pos[i][1] + off[1], sp.pos[i][2] + off[2]];
            let r = 2.0 * sp.scale[i][0];
            y0 = y0.min(w[1] - r);
            y1 = y1.max(w[1] + r);
            push_splat(&mut sb, sp, i, [w[0], w[1] - Y_ORIGIN, w[2]]);
            ns += 1;
        }
    }
    debug_assert_eq!(sb.len(), ns as usize * SPLAT_BYTES, "splat record size (must match viewer/src/render.rs)");
    if qo + qt + ns == 0 {
        return None;
    }
    opaque.extend_from_slice(&trans);
    opaque.extend_from_slice(&sb);
    let raw = opaque.len();
    Some(Blob { level, x, z, data: lz4_flex::compress_prepend_size(&opaque), raw, qo, qt, ns, y0, y1 })
}

pub struct PipelineMeta<'a> {
    pub mc_version: &'a str,
    pub source_kind: &'a str,
    pub pbr: bool,
}

struct Entry {
    level: u32,
    x: i32,
    z: i32,
    y0: f32,
    y1: f32,
    qo: u32,
    qt: u32,
    ns: u32,
    file: usize,
    off: u64,
    len: usize,
    raw: usize,
}

pub struct Writer {
    dir: PathBuf,
    files: Vec<String>,
    entries: Vec<Entry>,
    /// level-4 columns (one per chunk: 16-block cells), keyed by chunk x, z
    cols: HashMap<(i32, i32), Col>,
    /// level-4 cells (16 blocks) of merged level-3 splats, keyed by chunk x, cell y, chunk z;
    /// moments relative to the cell's lower corner
    smom: HashMap<(i32, i32, i32), Vec<Moments>>,
    pub bytes: u64,
    pub splats: [u64; MAX_LEVEL as usize + 1],
    pub quads: [u64; MAX_LEVEL as usize + 1],
}

impl Writer {
    pub fn new(out: &Path) -> Result<Self> {
        let dir = out.join("viewer_cache");
        std::fs::create_dir_all(dir.join("tiles"))?;
        Ok(Writer {
            dir,
            files: Vec::new(),
            entries: Vec::new(),
            cols: HashMap::new(),
            smom: HashMap::new(),
            bytes: 0,
            splats: [0; MAX_LEVEL as usize + 1],
            quads: [0; MAX_LEVEL as usize + 1],
        })
    }

    /// lod3 cells of a chunk (2x2 columns of 8-block cells from world y `min_y`) -> one 16-block column.
    pub fn add_chunk_cells(&mut self, cx: i32, cz: i32, min_y: i32, cells: &[VCell]) {
        let ny = (cells.len() / 4) as i32;
        let cols: Vec<Col> = (0..4)
            .map(|k| {
                let (x, z) = (k % 2, k / 2);
                Col { y0: min_y, cells: (0..ny).map(|y| cells[((y * 2 + z) * 2 + x) as usize]).collect() }
            })
            .collect();
        if let Some(c) = merge_cols([[Some(&cols[0]), Some(&cols[1])], [Some(&cols[2]), Some(&cols[3])]], 8) {
            self.cols.insert((cx, cz), c);
        }
    }

    /// Level-3 splats of a chunk (chunk-local) -> moments of its 16-block cells.
    pub fn add_chunk_splats(&mut self, cx: i32, cz: i32, s: &Splats) {
        let mut cells: BTreeMap<i32, Vec<Moments>> = BTreeMap::new();
        for i in 0..s.len() {
            let cy = (s.pos[i][1] / 16.0).floor() as i32;
            cells.entry(cy).or_default().push(Moments::of(s, i, [0.0, -(cy * 16) as f64, 0.0]));
        }
        for (cy, list) in cells {
            self.smom.insert((cx, cy, cz), crate::splat::cluster(list, 16.0));
        }
    }

    fn write_file(&mut self, rel: String, blobs: Vec<Blob>) -> Result<()> {
        if blobs.is_empty() {
            return Ok(());
        }
        let fid = self.files.len();
        let path = self.dir.join(&rel);
        let mut f = std::io::BufWriter::with_capacity(1 << 22, std::fs::File::create(&path).with_context(|| path.display().to_string())?);
        let mut off = 0u64;
        for b in blobs {
            f.write_all(&b.data)?;
            self.quads[b.level as usize] += (b.qo + b.qt) as u64;
            self.splats[b.level as usize] += b.ns as u64;
            self.entries.push(Entry { level: b.level, x: b.x, z: b.z, y0: b.y0, y1: b.y1, qo: b.qo, qt: b.qt, ns: b.ns, file: fid, off, len: b.data.len(), raw: b.raw });
            off += b.data.len() as u64;
        }
        f.flush()?;
        self.bytes += off;
        self.files.push(rel);
        Ok(())
    }

    /// Blobs of all tiles (levels 0..3) of one region.
    pub fn write_region(&mut self, rx: i32, rz: i32, blobs: Vec<Blob>) -> Result<()> {
        self.write_file(format!("tiles/r.{rx}.{rz}.bin"), blobs)
    }

    /// Build and write the coarse levels, the texture atlas and the manifest.
    pub fn finish(mut self, mats: &[Material], out: &Path, info: &str, meta: &PipelineMeta<'_>) -> Result<serde_json::Value> {
        let t = std::time::Instant::now();
        let mut level_cols: HashMap<(i32, i32), Col> = std::mem::take(&mut self.cols);
        let mut level_mom: HashMap<(i32, i32, i32), Vec<Moments>> = std::mem::take(&mut self.smom);
        let mut blobs = Vec::new();
        let mut level_stats = Vec::new();
        for level in 4..=MAX_LEVEL {
            if level > 4 {
                // merge 2x2 columns of the level below
                let c = cell_size(level - 1);
                let mut keys: Vec<(i32, i32)> = level_cols.keys().map(|&(x, z)| (x.div_euclid(2), z.div_euclid(2))).collect();
                keys.sort();
                keys.dedup();
                let prev = &level_cols;
                let next: Vec<((i32, i32), Col)> = keys
                    .par_iter()
                    .filter_map(|&(x, z)| {
                        let g = |dx: i32, dz: i32| prev.get(&(2 * x + dx, 2 * z + dz));
                        merge_cols([[g(0, 0), g(1, 0)], [g(0, 1), g(1, 1)]], c).map(|col| ((x, z), col))
                    })
                    .collect();
                level_cols = next.into_iter().collect();
                // splat clusters: 2x2x2 cells -> one (shifted to the parent's corner), re-clustered
                let mut nm: BTreeMap<(i32, i32, i32), Vec<Moments>> = BTreeMap::new();
                for (&(x, y, z), ms) in &level_mom {
                    let d = [(x.rem_euclid(2) * c) as f64, (y.rem_euclid(2) * c) as f64, (z.rem_euclid(2) * c) as f64];
                    let e = nm.entry((x.div_euclid(2), y.div_euclid(2), z.div_euclid(2))).or_default();
                    for m in ms {
                        let mut t = Moments::default();
                        t.add(m, d);
                        e.push(t);
                    }
                }
                let cl2 = cell_size(level) as f32;
                level_mom = nm.into_par_iter().map(|(k, list)| (k, crate::splat::cluster(list, cl2))).collect();
            }
            // splats per node (positions relative to the node's x0/z0, world y)
            let cl = cell_size(level);
            let mut node_splats: HashMap<(i32, i32), Splats> = HashMap::new();
            let mut mk: Vec<&(i32, i32, i32)> = level_mom.keys().collect();
            mk.sort();
            for k in mk {
                let &(x, y, z) = k;
                let (nx, nz) = (x.div_euclid(16), z.div_euclid(16));
                let sp = node_splats.entry((nx, nz)).or_default();
                let n0 = sp.len();
                for m in &level_mom[k] {
                    m.emit(cl as f32, sp);
                }
                for p in &mut sp.pos[n0..] {
                    p[0] += ((x - nx * 16) * cl) as f32;
                    p[1] += (y * cl) as f32;
                    p[2] += ((z - nz * 16) * cl) as f32;
                }
            }
            // nodes = 16x16 columns
            let mut nodes: Vec<(i32, i32)> = level_cols.keys().map(|&(x, z)| (x.div_euclid(16), z.div_euclid(16))).collect();
            nodes.extend(node_splats.keys().copied());
            nodes.sort();
            nodes.dedup();
            let cols = &level_cols;
            let ns_ref = &node_splats;
            let lb: Vec<Blob> = nodes.par_iter().filter_map(|&(nx, nz)| mesh_node(level, nx, nz, cols, ns_ref.get(&(nx, nz)), mats)).collect();
            level_stats.push(serde_json::json!({"level": level, "columns": level_cols.len(), "nodes": nodes.len(), "nonempty": lb.len(), "quads": lb.iter().map(|b| (b.qo + b.qt) as u64).sum::<u64>(), "splats": lb.iter().map(|b| b.ns as u64).sum::<u64>()}));
            blobs.extend(lb);
        }
        self.write_file("coarse.bin".into(), blobs)?;
        let coarse_s = t.elapsed().as_secs_f64();
        let atlas_bytes = write_atlas(&self.dir.join("atlas.bin"), mats, out)?;
        let has_pbr = meta.pbr && mats.iter().any(|m| m.normal_map.is_some() || m.orm_map.is_some());
        let pbr_atlas_bytes = if has_pbr { Some(write_pbr_atlas(&self.dir.join("atlas_pbr.bin"), mats, out)?) } else { None };

        // manifest (v2: backwards-compatible with v1 readers; adds optional pbr_atlas + pipeline)
        let mut s = String::with_capacity(self.entries.len() * 64 + mats.len() * 48);
        s.push_str("{\n\"version\": 2,\n");
        if pbr_atlas_bytes.is_some() {
            s.push_str("\"pbr_atlas\": \"atlas_pbr.bin\",\n");
        }
        let pipeline = serde_json::json!({
            "producer": "duerer",
            "producer_version": env!("CARGO_PKG_VERSION"),
            "mc_version": meta.mc_version,
            "source_kind": meta.source_kind,
        });
        s.push_str(&format!("\"pipeline\": {pipeline},\n"));
        s.push_str(&format!("\"info\": {},\n\"max_level\": {MAX_LEVEL},\n\"y_origin\": {Y_ORIGIN},\n", serde_json::to_string(info)?));
        s.push_str(&format!("\"files\": {},\n", serde_json::to_string(&self.files)?));
        s.push_str("\"materials\": [\n");
        for (i, m) in mats.iter().enumerate() {
            let k = match m.kind {
                MatKind::Opaque => 0,
                MatKind::Cutout => 1,
                MatKind::Translucent => 2,
                MatKind::Water => 3,
                MatKind::Lava => 4,
                MatKind::Glow => 5,
            };
            let e = m.emissive.as_ref().map(|e| e.1).unwrap_or(if m.kind == MatKind::Lava { -1.0 } else { 0.0 });
            s.push_str(&format!("[{k},{e:.3},{:.4},{:.4},{:.4}]{}\n", m.color[0], m.color[1], m.color[2], if i + 1 < mats.len() { "," } else { "" }));
        }
        s.push_str("],\n\"nodes\": [\n");
        for (i, e) in self.entries.iter().enumerate() {
            let ns = if e.ns > 0 { format!(",{}", e.ns) } else { String::new() };
            s.push_str(&format!(
                "[{},{},{},{},{},{},{},{},{},{},{}{ns}]{}\n",
                e.level,
                e.x,
                e.z,
                e.y0.floor(),
                e.y1.ceil(),
                e.qo,
                e.qt,
                e.file,
                e.off,
                e.len,
                e.raw,
                if i + 1 < self.entries.len() { "," } else { "" }
            ));
        }
        s.push_str("]\n}\n");
        std::fs::write(self.dir.join("manifest.json"), &s)?;
        Ok(serde_json::json!({
            "nodes": self.entries.len(),
            "files": self.files.len(),
            "blob_bytes": self.bytes,
            "atlas_bytes": atlas_bytes,
            "pbr_atlas_bytes": pbr_atlas_bytes,
            "quads_per_level": self.quads,
            "splats_per_level": self.splats,
            "coarse_levels": level_stats,
            "coarse_seconds": coarse_s,
        }))
    }
}

/// Mesh one coarse node (16x16 columns) from the columns of its level.
fn mesh_node(level: u32, nx: i32, nz: i32, cols: &HashMap<(i32, i32), Col>, splats: Option<&Splats>, mats: &[Material]) -> Option<Blob> {
    let sp: Vec<(&Splats, [f32; 3])> = splats.map(|s| (s, [0.0f32; 3])).into_iter().collect();
    let c = cell_size(level);
    let (x0, z0) = (nx * 16, nz * 16);
    // 18 x 18 columns incl. margin
    let col = |x: i32, z: i32| cols.get(&(x0 + x, z0 + z));
    let mut ylo = i32::MAX;
    let mut yhi = i32::MIN;
    for z in 0..16 {
        for x in 0..16 {
            if let Some(k) = col(x, z) {
                ylo = ylo.min(k.y0);
                yhi = yhi.max(k.y0 + k.cells.len() as i32 * c);
            }
        }
    }
    if ylo == i32::MAX {
        return encode(level, nx, nz, &[], &sp, mats);
    }
    let ny = (yhi - ylo) / c;
    let below = VCell { class: 1, opaque: true, vis: false, ..AIR_VIS };
    let cell = |x: i32, y: i32, z: i32| -> VCell {
        match col(x, z) {
            None => AIR_VIS,
            Some(k) => {
                let wy = ylo + y * c;
                k.get(wy, c).unwrap_or(if wy < k.y0 { below } else { AIR_VIS })
            }
        }
    };
    // per column: top non-air cell index in node y units
    let top = |x: i32, z: i32| -> i32 { col(x, z).map(|k| (k.y0 - ylo) / c + k.top()).unwrap_or(-1) };
    let mut gm = Greedy::default();
    let mut fluid_faces: Vec<(u32, [[f32; 3]; 4], [f32; 3], Dir)> = Vec::new();
    for z in 0..16 {
        for x in 0..16 {
            if col(x, z).is_none() {
                continue;
            }
            let own_top = top(x, z);
            for y in 0..ny {
                let cl = cell(x, y, z);
                if cl.class == 0 {
                    continue;
                }
                for d in Dir::ALL {
                    let (dx, dy, dz) = d.offset();
                    let (ax, ay, az) = (x + dx, y + dy, z + dz);
                    let nb = cell(ax, ay, az);
                    if cl.class == 2 {
                        // fluid: top surface and sides against air
                        let show = match d {
                            Dir::Down => false,
                            _ => nb.class == 0 && nb.vis,
                        };
                        if show {
                            let m = cl.mats[0];
                            if m == u16::MAX {
                                continue;
                            }
                            let (fx, fy, fz) = ((x * c) as f32, (ylo + y * c) as f32, (z * c) as f32);
                            let topy = cl.fluid_top.min(fy + c as f32).max(fy);
                            let (from, to) =
                                if d == Dir::Up { ([fx, topy, fz], [fx + c as f32, topy, fz + c as f32]) } else { ([fx, fy, fz], [fx + c as f32, topy, fz + c as f32]) };
                            if d != Dir::Up && to[1] - from[1] < 1e-3 {
                                continue;
                            }
                            fluid_faces.push((m as u32, face_corners(d, from, to), d.vec(), d));
                        }
                        continue;
                    }
                    let mut show = match nb.class {
                        0 | 2 => nb.vis,
                        _ => !nb.opaque && nb.mats[0] != cl.mats[0],
                    };
                    // node border: keep a skirt near the surface (the neighbour may use another level)
                    let border = ax < 0 || az < 0 || ax >= 16 || az >= 16;
                    if !show && border && nb.class == 1 && y >= own_top.min(top(ax, az)) - 1 {
                        show = true;
                    }
                    if !show {
                        continue;
                    }
                    let m = match d {
                        Dir::Up => cl.mats[0],
                        Dir::Down => cl.mats[2],
                        _ => cl.mats[1],
                    };
                    if m == u16::MAX {
                        continue;
                    }
                    let (pos, st) = crate::lod::unit_face(d);
                    if let Some(mi) = merge_info(&pos, &st, d.vec()) {
                        gm.push(m as u32, mi, [x, y, z]);
                    }
                }
            }
        }
    }
    let mut coarse = BTreeMap::new();
    gm.flush(&mut coarse);
    let cf = c as f32;
    let mut out: BTreeMap<u32, MeshBuf> = BTreeMap::new();
    for (mat, m) in coarse {
        let buf = out.entry(mat).or_default();
        for q in 0..m.quads {
            let p: [[f32; 3]; 4] = std::array::from_fn(|i| {
                let v = m.points[m.fvi[q * 4 + i] as usize];
                [v[0] * cf, ylo as f32 + v[1] * cf, v[2] * cf]
            });
            let s: [[f32; 2]; 4] = std::array::from_fn(|i| m.st[m.sti[q * 4 + i] as usize].map(|t| t * cf));
            buf.add(p, s, m.normals[m.ni[q] as usize]);
        }
    }
    for (mat, pos, n, d) in fluid_faces {
        let st = pos.map(|p| match d {
            Dir::Up => [p[0], -p[2]],
            Dir::North | Dir::South => [p[0], p[1]],
            _ => [p[2], p[1]],
        });
        out.entry(mat).or_default().add(pos, st, n);
    }
    let size = node_size(level) as f32;
    let _ = size;
    encode(level, nx, nz, &[(&out, [0.0; 3])], &sp, mats)
}

const TILE: u32 = 16;
const PER_ROW: u32 = 64;
const PAGE: u32 = TILE * PER_ROW;
const MIPS: u32 = 5;

/// Texture atlas: albedo pages, then emission pages; each mip level stored for all layers.
fn write_atlas(path: &Path, mats: &[Material], out: &Path) -> Result<u64> {
    let per_page = PER_ROW * PER_ROW;
    let pages = (mats.len() as u32).div_ceil(per_page).max(1);
    let layers = pages * 2;
    let load = |rel: &str| -> Option<image::RgbaImage> {
        let img = image::open(out.join(rel)).ok()?.to_rgba8();
        Some(if img.dimensions() != (TILE, TILE) { image::imageops::resize(&img, TILE, TILE, image::imageops::FilterType::Nearest) } else { img })
    };
    // tiles per layer (albedo, emission), 16x16 RGBA
    let tiles: Vec<([u8; 1024], Option<[u8; 1024]>)> = mats
        .par_iter()
        .map(|m| {
            let mut a = [0u8; 1024];
            match m.file.as_deref().and_then(load) {
                Some(img) => a.copy_from_slice(img.as_raw()),
                None => {
                    for p in a.chunks_mut(4) {
                        p.copy_from_slice(&[(m.color[0] * 255.0) as u8, (m.color[1] * 255.0) as u8, (m.color[2] * 255.0) as u8, 255]);
                    }
                }
            }
            let e = m.emissive.as_ref().and_then(|e| load(&e.0)).map(|img| {
                let mut b = [0u8; 1024];
                b.copy_from_slice(img.as_raw());
                b
            });
            (a, e)
        })
        .collect();
    let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
    f.write_all(b"DVAT")?;
    for v in [TILE, PER_ROW, pages, MIPS, mats.len() as u32] {
        f.write_all(&v.to_le_bytes())?;
    }
    let mut total = 24u64;
    for mip in 0..MIPS {
        let ts = TILE >> mip;
        let ps = PAGE >> mip;
        for layer in 0..layers {
            let mut img = vec![0u8; (ps * ps * 4) as usize];
            let (emis, page) = (layer >= pages, layer % pages);
            for slot in 0..per_page {
                let id = (page * per_page + slot) as usize;
                if id >= tiles.len() {
                    break;
                }
                let src = if emis {
                    match &tiles[id].1 {
                        Some(e) => e,
                        None => continue,
                    }
                } else {
                    &tiles[id].0
                };
                let (ox, oy) = ((slot % PER_ROW) * ts, (slot / PER_ROW) * ts);
                let k = 1 << mip; // source texels per output texel
                for y in 0..ts {
                    for x in 0..ts {
                        let (mut acc, mut aw, mut asum) = ([0u32; 3], 0u32, 0u32);
                        for sy in 0..k {
                            for sx in 0..k {
                                let i = (((y * k + sy) * TILE + x * k + sx) * 4) as usize;
                                let a = src[i + 3] as u32;
                                for c in 0..3 {
                                    acc[c] += src[i + c] as u32 * a;
                                }
                                aw += a;
                                asum += a;
                            }
                        }
                        let n = k * k;
                        let o = (((oy + y) * ps + ox + x) * 4) as usize;
                        for c in 0..3 {
                            img[o + c] = acc[c].checked_div(aw).unwrap_or(0) as u8;
                        }
                        img[o + 3] = (asum / n) as u8;
                    }
                }
            }
            f.write_all(&img)?;
            total += img.len() as u64;
        }
    }
    f.flush()?;
    Ok(total)
}

/// Optional LabPBR atlas (`atlas_pbr.bin`): exact same 24-byte DVAT header as `atlas.bin`,
/// followed by `MIPS` mip levels with `pages * 2` RGBA8 pages each:
/// - Layers `0..pages`: Normal + AO (R,G,B = OpenGL tangent normal, A = occlusion; neutral [128, 128, 255, 255])
/// - Layers `pages..2*pages`: ORM (R = occlusion, G = roughness, B = metallic, A = 255; neutral [255, 230, 0, 255])
pub fn write_pbr_atlas(path: &Path, mats: &[Material], out: &Path) -> Result<u64> {
    let per_page = PER_ROW * PER_ROW;
    let pages = (mats.len() as u32).div_ceil(per_page).max(1);
    let layers = pages * 2;
    let load = |rel: &str| -> Option<image::RgbaImage> {
        let img = image::open(out.join(rel)).ok()?.to_rgba8();
        Some(if img.dimensions() != (TILE, TILE) { image::imageops::resize(&img, TILE, TILE, image::imageops::FilterType::Nearest) } else { img })
    };
    let tiles: Vec<([u8; 1024], [u8; 1024])> = mats
        .par_iter()
        .map(|m| {
            let n_img = m.normal_map.as_deref().and_then(load);
            let o_img = m.orm_map.as_deref().and_then(load);
            let mut nrm = [0u8; 1024];
            let mut orm = [0u8; 1024];
            for i in 0..256usize {
                let x = (i as u32) % TILE;
                let y = (i as u32) / TILE;
                let np = n_img.as_ref().map(|im| im.get_pixel(x, y).0).unwrap_or([128, 128, 255, 255]);
                let op = o_img.as_ref().map(|im| im.get_pixel(x, y).0).unwrap_or([255, 230, 0, 255]);
                let b = i * 4;
                // Layers 0..pages: Normal RGB + AO in Alpha
                nrm[b..b + 4].copy_from_slice(&[np[0], np[1], np[2], op[0]]);
                // Layers pages..2*pages: ORM (R=AO, G=roughness, B=metallic, A=255)
                orm[b..b + 4].copy_from_slice(&[op[0], op[1], op[2], 255]);
            }
            (nrm, orm)
        })
        .collect();

    let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
    f.write_all(b"DVAT")?;
    for v in [TILE, PER_ROW, pages, MIPS, mats.len() as u32] {
        f.write_all(&v.to_le_bytes())?;
    }
    let mut total = 24u64;
    for mip in 0..MIPS {
        let ts = TILE >> mip;
        let ps = PAGE >> mip;
        for layer in 0..layers {
            let mut img = vec![0u8; (ps * ps * 4) as usize];
            let (is_orm, page) = (layer >= pages, layer % pages);
            for slot in 0..per_page {
                let id = (page * per_page + slot) as usize;
                if id >= tiles.len() {
                    break;
                }
                let src = if is_orm { &tiles[id].1 } else { &tiles[id].0 };
                let (ox, oy) = ((slot % PER_ROW) * ts, (slot / PER_ROW) * ts);
                let k = 1 << mip;
                for y in 0..ts {
                    for x in 0..ts {
                        let o = (((oy + y) * ps + ox + x) * 4) as usize;
                        if k == 1 {
                            let i = ((y * TILE + x) * 4) as usize;
                            img[o..o + 4].copy_from_slice(&src[i..i + 4]);
                        } else if is_orm {
                            let mut acc = [0u32; 4];
                            for sy in 0..k {
                                for sx in 0..k {
                                    let i = (((y * k + sy) * TILE + x * k + sx) * 4) as usize;
                                    for c in 0..4 {
                                        acc[c] += src[i + c] as u32;
                                    }
                                }
                            }
                            let n = k * k;
                            for c in 0..4 {
                                img[o + c] = (acc[c] / n) as u8;
                            }
                        } else {
                            let (mut nx, mut ny, mut nz, mut ao) = (0.0f32, 0.0f32, 0.0f32, 0u32);
                            for sy in 0..k {
                                for sx in 0..k {
                                    let i = (((y * k + sy) * TILE + x * k + sx) * 4) as usize;
                                    nx += src[i] as f32 / 255.0 * 2.0 - 1.0;
                                    ny += src[i + 1] as f32 / 255.0 * 2.0 - 1.0;
                                    nz += src[i + 2] as f32 / 255.0 * 2.0 - 1.0;
                                    ao += src[i + 3] as u32;
                                }
                            }
                            let len = (nx * nx + ny * ny + nz * nz).sqrt();
                            let (ux, uy, uz) = if len > 1e-6 { (nx / len, ny / len, nz / len) } else { (0.0, 0.0, 1.0) };
                            let enc = |v: f32| ((v * 0.5 + 0.5) * 255.0).round().clamp(0.0, 255.0) as u8;
                            img[o] = enc(ux);
                            img[o + 1] = enc(uy);
                            img[o + 2] = enc(uz);
                            img[o + 3] = (ao / (k * k)) as u8;
                        }
                    }
                }
            }
            f.write_all(&img)?;
            total += img.len() as u64;
        }
    }
    f.flush()?;
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(m: u16) -> VCell {
        VCell { class: 1, opaque: true, vis: true, mats: [m, m + 100, m + 200], fluid_top: 0.0 }
    }

    /// Full cells merge to solid with the top layer's material; a lone sub cell vanishes; water wins
    /// over a submerged floor and keeps its surface height.
    #[test]
    fn merge_rules() {
        let mut subs = Vec::new();
        for y in 0..2 {
            for z in 0..2 {
                for x in 0..2 {
                    subs.push((solid(if y == 1 { 2 } else { 1 }), x, y, z));
                }
            }
        }
        let c = merge(&subs);
        assert_eq!((c.class, c.mats[0]), (1, 2));
        let lone = merge(&[
            (solid(1), 0, 0, 0),
            (AIR_VIS, 1, 0, 0),
            (AIR_VIS, 0, 1, 0),
            (AIR_VIS, 1, 1, 0),
            (AIR_VIS, 0, 0, 1),
            (AIR_VIS, 1, 0, 1),
            (AIR_VIS, 0, 1, 1),
            (AIR_VIS, 1, 1, 1),
        ]);
        assert_eq!(lone.class, 0);
        let w = VCell { class: 2, opaque: false, vis: true, mats: [7; 3], fluid_top: 62.875 };
        let mut lake = Vec::new();
        for z in 0..2 {
            for x in 0..2 {
                lake.push((solid(1), x, 0, z));
                lake.push((w, x, 1, z));
            }
        }
        let c = merge(&lake);
        assert_eq!((c.class, c.mats[0], c.fluid_top), (2, 7, 62.875));
    }

    /// A flat 16x16-column plateau at one coarse level meshes to a closed box whose top uses the top material.
    #[test]
    fn coarse_node_of_a_plateau() {
        let mats: Vec<Material> = (0..300)
            .map(|i| Material {
                name: format!("m{i}"),
                file: None,
                kind: MatKind::Opaque,
                color: [0.5; 3],
                layers: vec![],
                force: None,
                emissive: None,
                coverage: 1.0,
                normal_map: None,
                orm_map: None,
            })
            .collect();
        let mut cols = HashMap::new();
        for z in 0..16 {
            for x in 0..16 {
                cols.insert((x, z), Col { y0: 0, cells: vec![solid(1), solid(1), solid(2)] });
            }
        }
        let b = mesh_node(4, 0, 0, &cols, None, &mats).expect("geometry");
        assert_eq!((b.y0, b.y1), (0.0, 48.0));
        let raw = lz4_flex::decompress_size_prepended(&b.data).unwrap();
        assert_eq!(raw.len(), (b.qo as usize) * 4 * 20);
        // greedy: top + 4 sides, no bottom (below the world counts as solid) (sides split by material rows at most)
        assert!(b.qo <= 6 + 8, "{} quads", b.qo);
        let mats_used: std::collections::BTreeSet<u16> = raw.chunks(20).map(|v| u16::from_le_bytes([v[6], v[7]])).collect();
        assert!(mats_used.contains(&2) && mats_used.contains(&101) && !mats_used.contains(&201), "{mats_used:?}");
    }

    #[test]
    fn pbr_atlas_and_manifest_v2() {
        let dir = std::env::temp_dir().join(format!("duerer_vcache_pbr_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("textures")).unwrap();
        // Material 0: has normal and orm maps
        let n_img = image::RgbaImage::from_pixel(16, 16, image::Rgba([200, 100, 250, 255]));
        let o_img = image::RgbaImage::from_pixel(16, 16, image::Rgba([180, 64, 255, 255]));
        n_img.save(dir.join("textures/iron_n.png")).unwrap();
        o_img.save(dir.join("textures/iron_orm.png")).unwrap();
        let mats = vec![
            Material {
                name: "iron".into(),
                file: None,
                kind: MatKind::Opaque,
                color: [0.8; 3],
                layers: vec![],
                force: None,
                emissive: None,
                coverage: 1.0,
                normal_map: Some("textures/iron_n.png".into()),
                orm_map: Some("textures/iron_orm.png".into()),
            },
            Material {
                name: "stone".into(),
                file: None,
                kind: MatKind::Opaque,
                color: [0.5; 3],
                layers: vec![],
                force: None,
                emissive: None,
                coverage: 1.0,
                normal_map: None,
                orm_map: None,
            },
        ];
        let mut w = Writer::new(&dir).unwrap();
        w.add_chunk_cells(0, 0, 0, &[VCell { class: 1, opaque: true, vis: true, mats: [0, 0, 0], fluid_top: 0.0 }; 4]);
        let stats = w.finish(&mats, &dir, "test", &PipelineMeta { mc_version: "26.3", source_kind: "world", pbr: true }).unwrap();
        assert!(stats["pbr_atlas_bytes"].as_u64().is_some());

        let cache_dir = dir.join("viewer_cache");
        let bytes = std::fs::read(cache_dir.join("atlas_pbr.bin")).unwrap();
        assert_eq!(&bytes[0..4], b"DVAT");
        let hdr = |i: usize| u32::from_le_bytes(bytes[4 + i * 4..8 + i * 4].try_into().unwrap());
        assert_eq!((hdr(0), hdr(1), hdr(2), hdr(3), hdr(4)), (16, 64, 1, 5, 2));
        // Layer 0 (normal+AO), slot 0 (x=0, y=0): [200, 100, 250, 180]
        assert_eq!(&bytes[24..28], &[200, 100, 250, 180]);
        // Layer 0 (normal+AO), slot 1 (x=16, y=0): neutral [128, 128, 255, 255]
        let s1 = 24 + 16 * 4;
        assert_eq!(&bytes[s1..s1 + 4], &[128, 128, 255, 255]);
        // Layer 1 (ORM), page offset = 1024 * 1024 * 4
        let layer1 = 24 + 1024 * 1024 * 4;
        // Slot 0: [180, 64, 255, 255]
        assert_eq!(&bytes[layer1..layer1 + 4], &[180, 64, 255, 255]);
        // Slot 1: neutral [255, 230, 0, 255]
        assert_eq!(&bytes[layer1 + 16 * 4..layer1 + 16 * 4 + 4], &[255, 230, 0, 255]);

        let manifest: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(cache_dir.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(manifest["version"], 2);
        assert_eq!(manifest["pbr_atlas"], "atlas_pbr.bin");
        assert_eq!(manifest["pipeline"]["producer"], "duerer");
        assert_eq!(manifest["pipeline"]["producer_version"], "0.6.0");
        assert_eq!(manifest["pipeline"]["mc_version"], "26.3");
        assert_eq!(manifest["pipeline"]["source_kind"], "world");

        // When pbr = false, atlas_pbr.bin is omitted
        let dir2 = std::env::temp_dir().join(format!("duerer_vcache_nopbr_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir2);
        std::fs::create_dir_all(&dir2).unwrap();
        let mut w2 = Writer::new(&dir2).unwrap();
        w2.add_chunk_cells(0, 0, 0, &[VCell { class: 1, opaque: true, vis: true, mats: [0, 0, 0], fluid_top: 0.0 }; 4]);
        w2.finish(&[mats[1].clone()], &dir2, "test", &PipelineMeta { mc_version: "26.3", source_kind: "litematic", pbr: false }).unwrap();
        assert!(!dir2.join("viewer_cache/atlas_pbr.bin").exists());
        let m2: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir2.join("viewer_cache/manifest.json")).unwrap()).unwrap();
        assert_eq!(m2["version"], 2);
        assert!(m2.get("pbr_atlas").is_none());
        assert_eq!(m2["pipeline"]["source_kind"], "litematic");

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }
}
