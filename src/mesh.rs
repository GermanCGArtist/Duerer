//! Dense block tile (export chunks + 1-chunk halo), sky-visibility flood fill, and
//! per-chunk meshing with face culling.
//!
//! Culling rules for a quad with a `cullface` direction d:
//!   * the neighbour's side facing us is fully covered by an opaque quad → hidden
//!   * glass-like blocks hide faces against the same block
//!   * cave culling: the neighbour cell must be reachable from the sky (flood fill)
//!
//! Quads without a cullface (plants, inner stair faces) are kept if their own cell is
//! reachable from the sky.
//!
//! TODO(lod): a coarse LOD could reuse `Tile` (e.g. 2×2×2 majority downsample, or one
//!   point per visible top face) and write a `lod1` variant next to the full mesh.
//! TODO(greedy): merging coplanar same-material faces needs repeat-wrapped UVs; would
//!   cut file size ~3–5× on flat terrain.

use crate::anvil::{ChunkColumn, SectionBlocks};
use crate::model::{Baked, Dir, Fluid, default_uv, face_corners};
use crate::registry::AIR;
use rustc_hash::FxHashMap;
use std::collections::{BTreeMap, HashMap, HashSet};

pub struct Tile {
    pub cx0: i32,
    pub cz0: i32,
    pub min_y: i32,
    pub height: usize,
    pub dx: usize,
    pub dz: usize,
    pub blocks: Vec<u16>,
    pub visible: Vec<u64>,
    /// Biome ids at 4x4x4 resolution, index = (by * bz_n + bz) * bx_n + bx.
    pub biomes: Vec<u16>,
}

/// Lookup result for a cell.
#[derive(Clone, Copy)]
pub enum Cell {
    Block(u16, bool),
    /// Below the world: opaque, never visible.
    Below,
}

impl Tile {
    pub fn new(cx0: i32, cz0: i32, wc: usize, dc: usize, min_y: i32, height: usize) -> Self {
        let (dx, dz) = (wc * 16, dc * 16);
        let n = dx * dz * height;
        Tile { cx0, cz0, min_y, height, dx, dz, blocks: vec![AIR; n], visible: vec![0; n.div_ceil(64)], biomes: vec![0; (dx / 4) * (dz / 4) * height.div_ceil(4)] }
    }

    #[inline]
    pub fn idx(&self, lx: usize, ly: usize, lz: usize) -> usize {
        (ly * self.dz + lz) * self.dx + lx
    }

    pub fn insert(&mut self, c: &ChunkColumn) {
        let lcx = (c.cx - self.cx0) as usize;
        let lcz = (c.cz - self.cz0) as usize;
        let (bxn, bzn, byn) = (self.dx / 4, self.dz / 4, self.height.div_ceil(4));
        for (sy, cells) in &c.biomes {
            let base = (sy * 16 - self.min_y) / 4;
            for cy in 0..4 {
                let by = base + cy;
                if by < 0 || by as usize >= byn {
                    continue;
                }
                for cz in 0..4 {
                    for cx in 0..4 {
                        let i = (by as usize * bzn + lcz * 4 + cz) * bxn + lcx * 4 + cx;
                        self.biomes[i] = cells[(cy * 16 + cz as i32 * 4 + cx as i32) as usize];
                    }
                }
            }
        }
        for (sy, sec) in &c.sections {
            let base_y = sy * 16 - self.min_y;
            if base_y < 0 || base_y as usize + 16 > self.height {
                continue;
            }
            for y in 0..16 {
                for z in 0..16 {
                    let row = self.idx(lcx * 16, base_y as usize + y, lcz * 16 + z);
                    match sec {
                        SectionBlocks::Uniform(id) => self.blocks[row..row + 16].fill(*id),
                        SectionBlocks::Dense(a) => self.blocks[row..row + 16].copy_from_slice(&a[y * 256 + z * 16..y * 256 + z * 16 + 16]),
                    }
                }
            }
        }
    }

    /// Biome id at world block coordinates (clamped to the tile).
    #[inline]
    pub fn biome(&self, x: i32, y: i32, z: i32) -> u16 {
        let (bxn, bzn, byn) = ((self.dx / 4) as i32, (self.dz / 4) as i32, self.height.div_ceil(4) as i32);
        let bx = ((x - self.cx0 * 16) >> 2).clamp(0, bxn - 1);
        let bz = ((z - self.cz0 * 16) >> 2).clamp(0, bzn - 1);
        let by = ((y - self.min_y) >> 2).clamp(0, byn - 1);
        self.biomes[((by * bzn + bz) * bxn + bx) as usize]
    }

    /// Biome-blended, quantised tint colour at a block (like the game's biome blend).
    pub fn tint_color(&self, colors: &[[[u8; 3]; 4]], kind: crate::biome::TintKind, x: i32, y: i32, z: i32, radius: i32, step: u8) -> [u8; 3] {
        let k = kind as usize;
        let mut sum = [0u32; 3];
        let mut n = 0u32;
        for dz in -radius..=radius {
            for dx in -radius..=radius {
                let c = colors.get(self.biome(x + dx, y, z + dz) as usize).map(|c| c[k]).unwrap_or_else(|| crate::biome::default_color(kind));
                for i in 0..3 {
                    sum[i] += c[i] as u32;
                }
                n += 1;
            }
        }
        crate::biome::quantize(sum.map(|v| v as f32 / n as f32), step)
    }

    #[inline]
    fn vis(&self, i: usize) -> bool {
        self.visible[i >> 6] >> (i & 63) & 1 != 0
    }
    #[inline]
    fn set_vis(&mut self, i: usize) {
        self.visible[i >> 6] |= 1 << (i & 63);
    }

    /// Cell at world coordinates.
    #[inline]
    pub fn cell(&self, x: i32, y: i32, z: i32) -> Cell {
        let ly = y - self.min_y;
        if ly < 0 {
            return Cell::Below;
        }
        let lx = x - self.cx0 * 16;
        let lz = z - self.cz0 * 16;
        if ly as usize >= self.height || lx < 0 || lz < 0 || lx as usize >= self.dx || lz as usize >= self.dz {
            return Cell::Block(AIR, true);
        }
        let i = self.idx(lx as usize, ly as usize, lz as usize);
        Cell::Block(self.blocks[i], self.vis(i))
    }

    /// Mark every non-opaque cell reachable from the sky. Extra seeds:
    /// * `seed_walls`: the tile's outer walls (conservative: caves may continue beyond the halo)
    /// * `edge_seeds`: the boundary columns of the export box (closed-edge mode: the side caps are
    ///   cross-sections, so caves cut by them are visible from outside)
    pub fn flood(&mut self, opaque: &[bool], seed_walls: bool, edge_seeds: Option<Clip>) -> usize {
        let (dx, dz, h) = (self.dx, self.dz, self.height);
        let mut stack: Vec<u32> = Vec::new();
        // Column pass from the top.
        for z in 0..dz {
            for x in 0..dx {
                for y in (0..h).rev() {
                    let i = self.idx(x, y, z);
                    if opaque[self.blocks[i] as usize] {
                        break;
                    }
                    self.set_vis(i);
                }
            }
        }
        // Seeds: horizontal neighbours of column-visible cells that the column pass missed.
        for y in 0..h {
            for z in 0..dz {
                for x in 0..dx {
                    let i = self.idx(x, y, z);
                    if !self.vis(i) {
                        let wall = seed_walls && (x == 0 || z == 0 || x == dx - 1 || z == dz - 1);
                        let edge = edge_seeds.is_some_and(|c| {
                            let (wx, wz) = (self.cx0 * 16 + x as i32, self.cz0 * 16 + z as i32);
                            wx >= c.x1 && wx <= c.x2 && wz >= c.z1 && wz <= c.z2 && (wx == c.x1 || wx == c.x2 || wz == c.z1 || wz == c.z2)
                        });
                        if (wall || edge) && !opaque[self.blocks[i] as usize] {
                            self.set_vis(i);
                            stack.push(i as u32);
                        }
                        continue;
                    }
                    let nb = [(x > 0).then(|| i - 1), (x + 1 < dx).then(|| i + 1), (z > 0).then(|| i - dx), (z + 1 < dz).then(|| i + dx)];
                    for j in nb.into_iter().flatten() {
                        if !self.vis(j) && !opaque[self.blocks[j] as usize] {
                            self.set_vis(j);
                            stack.push(j as u32);
                        }
                    }
                }
            }
        }
        let layer = dx * dz;
        while let Some(i) = stack.pop() {
            let i = i as usize;
            let x = i % dx;
            let z = (i / dx) % dz;
            let y = i / layer;
            let nb = [
                (x > 0).then(|| i - 1),
                (x + 1 < dx).then(|| i + 1),
                (z > 0).then(|| i - dx),
                (z + 1 < dz).then(|| i + dx),
                (y > 0).then(|| i - layer),
                (y + 1 < h).then(|| i + layer),
            ];
            for j in nb.into_iter().flatten() {
                if !self.vis(j) && !opaque[self.blocks[j] as usize] {
                    self.set_vis(j);
                    stack.push(j as u32);
                }
            }
        }
        self.visible.iter().map(|w| w.count_ones() as usize).sum()
    }

    pub fn mark_all_visible(&mut self) {
        self.visible.fill(u64::MAX);
    }
}

#[derive(Default)]
pub struct MeshBuf {
    pub points: Vec<[f32; 3]>,
    /// point key includes the face's normal id: points are only shared between faces with the
    /// same normal, so renderers that compute smooth vertex normals still get exact face normals
    pmap: FxHashMap<[i32; 4], u32>,
    pub fvi: Vec<u32>,
    pub st: Vec<[f32; 2]>,
    stmap: FxHashMap<[i32; 2], u32>,
    pub sti: Vec<u32>,
    pub normals: Vec<[f32; 3]>,
    nmap: FxHashMap<[i32; 3], u32>,
    pub ni: Vec<u32>,
    pub quads: usize,
}

const Q: f32 = 4096.0;

impl MeshBuf {
    pub fn add(&mut self, pos: [[f32; 3]; 4], uv: [[f32; 2]; 4], n: [f32; 3]) {
        let k = [(n[0] * 1000.0).round() as i32, (n[1] * 1000.0).round() as i32, (n[2] * 1000.0).round() as i32];
        let l = self.normals.len() as u32;
        let nid = *self.nmap.entry(k).or_insert_with(|| l);
        if nid == l {
            self.normals.push(n);
        }
        for i in 0..4 {
            let p = pos[i];
            let k = [(p[0] * Q).round() as i32, (p[1] * Q).round() as i32, (p[2] * Q).round() as i32, nid as i32];
            let l = self.points.len() as u32;
            let id = *self.pmap.entry(k).or_insert_with(|| l);
            if id == l {
                self.points.push(p);
            }
            self.fvi.push(id);
            let t = uv[i];
            let k = [(t[0] * Q).round() as i32, (t[1] * Q).round() as i32];
            let l = self.st.len() as u32;
            let id = *self.stmap.entry(k).or_insert_with(|| l);
            if id == l {
                self.st.push(t);
            }
            self.sti.push(id);
        }
        self.ni.push(nid);
        self.quads += 1;
    }

    /// Append all quads of `other`, translated by `off` (merging chunk meshes into a tile mesh).
    pub fn append(&mut self, other: &MeshBuf, off: [f32; 3]) {
        for q in 0..other.quads {
            let mut pos = [[0.0f32; 3]; 4];
            let mut uv = [[0.0f32; 2]; 4];
            for i in 0..4 {
                let p = other.points[other.fvi[q * 4 + i] as usize];
                pos[i] = [p[0] + off[0], p[1] + off[1], p[2] + off[2]];
                uv[i] = other.st[other.sti[q * 4 + i] as usize];
            }
            self.add(pos, uv, other.normals[other.ni[q] as usize]);
        }
    }

    pub fn extent(&self) -> ([f32; 3], [f32; 3]) {
        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
        for p in &self.points {
            for i in 0..3 {
                lo[i] = lo[i].min(p[i]);
                hi[i] = hi[i].max(p[i]);
            }
        }
        (lo, hi)
    }
}

/// Block-coordinate clip box (inclusive), applied to x/z.
#[derive(Clone, Copy, Debug)]
pub struct Clip {
    pub x1: i32,
    pub z1: i32,
    pub x2: i32,
    pub z2: i32,
}

pub const FLUID_TOP: f32 = 14.0 / 16.0;

/// NBT-dependent geometry of one block entity (world block position, material, block-local quads).
pub type Placed = ([i32; 3], u32, Vec<crate::bentity::QuadUv>);

/// Biome tint lookup for meshing: per-biome colours, the materials created for each
/// (template, colour), blend radius and quantisation step.
pub struct TintCtx<'a> {
    pub colors: &'a [[[u8; 3]; 4]],
    pub map: &'a HashMap<(u32, [u8; 3]), u32>,
    pub radius: i32,
    pub step: u8,
}

/// All (template, colour) pairs a chunk needs, so materials can be created before the
/// parallel meshing pass.
pub fn collect_tints(tile: &Tile, baked: &[Baked], cx: i32, cz: i32, clip: Option<Clip>, colors: &[[[u8; 3]; 4]], radius: i32, step: u8) -> HashSet<(u32, [u8; 3])> {
    let mut out = HashSet::new();
    let (lcx, lcz) = ((cx - tile.cx0) as usize, (cz - tile.cz0) as usize);
    for ly in 0..tile.height {
        let wy = tile.min_y + ly as i32;
        for z in 0..16 {
            let wz = cz * 16 + z as i32;
            for x in 0..16 {
                let wx = cx * 16 + x as i32;
                if let Some(c) = clip
                    && (wx < c.x1 || wx > c.x2 || wz < c.z1 || wz > c.z2)
                {
                    continue;
                }
                let b = &baked[tile.blocks[tile.idx(lcx * 16 + x, ly, lcz * 16 + z)] as usize];
                for &(tpl, k) in &b.tint_tpls {
                    out.insert((tpl, tile.tint_color(colors, k, wx, wy, wz, radius, step)));
                }
            }
        }
    }
    out
}

/// `closed`: treat everything outside the clip box and below the world as visible air, so the
/// export gets solid side walls (cross-sections) and a bedrock floor instead of open cuts.
#[allow(clippy::too_many_arguments)]
#[cfg(test)] // tests; the exporter calls mesh_chunk_detail
pub fn mesh_chunk(
    tile: &Tile,
    baked: &[Baked],
    cx: i32,
    cz: i32,
    clip: Option<Clip>,
    cave_cull: bool,
    closed: bool,
    greedy: bool,
    tints: Option<&TintCtx>,
    extras: &[Placed],
) -> BTreeMap<u32, MeshBuf> {
    mesh_chunk_detail(tile, baked, cx, cz, clip, cave_cull, closed, greedy, tints, extras, None).0
}

/// Visible full-detail quads of non-detail blocks with their world block position (splat LODs use
/// the ones inside cells the coarse mesh drops).
pub type SolidQuads = Vec<([i32; 3], crate::splat::DetailQuad)>;

/// Deterministic position-seeded hash (matching Minecraft `Mth.getSeed` distribution).
#[inline]
pub fn pos_seed(x: i32, y: i32, z: i32) -> u64 {
    let mut h = (x as i64 as u64).wrapping_mul(3129871) ^ (z as i64 as u64).wrapping_mul(116129781) ^ (y as i64 as u64);
    h = h.wrapping_mul(h).wrapping_mul(42317861).wrapping_add(h.wrapping_mul(11));
    (h >> 16) ^ (h >> 32)
}

#[inline]
fn select_variant(b: &Baked, wx: i32, wy: i32, wz: i32) -> &[crate::model::Quad] {
    if b.variant_quads.is_empty() {
        return &b.quads;
    }
    let total_w: u32 = b.variant_quads.iter().map(|(w, _)| *w).sum();
    if total_w == 0 {
        return &b.quads;
    }
    let mut r = (pos_seed(wx, wy, wz) % (total_w as u64)) as u32;
    for (w, qv) in &b.variant_quads {
        if r < *w {
            return qv;
        }
        r -= *w;
    }
    &b.quads
}

/// `mesh_chunk`, additionally returning every visible full-detail quad of the block states marked in
/// `detail` (chunk-local positions, resolved materials, before greedy merging) and, when `detail` is
/// given, those of all other blocks with their world position (`SolidQuads`), for splat LODs.
#[allow(clippy::too_many_arguments)]
pub fn mesh_chunk_detail(
    tile: &Tile,
    baked: &[Baked],
    cx: i32,
    cz: i32,
    clip: Option<Clip>,
    cave_cull: bool,
    closed: bool,
    greedy: bool,
    tints: Option<&TintCtx>,
    extras: &[Placed],
    detail: Option<&[bool]>,
) -> (BTreeMap<u32, MeshBuf>, Vec<crate::splat::DetailQuad>, SolidQuads) {
    let mut out: BTreeMap<u32, MeshBuf> = BTreeMap::new();
    let mut dq: Vec<crate::splat::DetailQuad> = Vec::new();
    let mut sq: SolidQuads = Vec::new();
    let mut gm = crate::greedy::Greedy::default();
    let cell = |x: i32, y: i32, z: i32| -> Cell {
        if closed {
            if y < tile.min_y {
                return Cell::Block(AIR, true);
            }
            if let Some(c) = clip
                && (x < c.x1 || x > c.x2 || z < c.z1 || z > c.z2)
            {
                return Cell::Block(AIR, true);
            }
        }
        tile.cell(x, y, z)
    };
    let lcx = (cx - tile.cx0) as usize;
    let lcz = (cz - tile.cz0) as usize;
    let below = |c: Cell| -> (Option<&Baked>, bool) {
        match c {
            Cell::Below => (None, false),
            Cell::Block(s, v) => (Some(&baked[s as usize]), v),
        }
    };
    for ly in 0..tile.height {
        let wy = tile.min_y + ly as i32;
        for z in 0..16 {
            let wz = cz * 16 + z as i32;
            if let Some(c) = clip
                && (wz < c.z1 || wz > c.z2)
            {
                continue;
            }
            for x in 0..16 {
                let wx = cx * 16 + x as i32;
                if let Some(c) = clip
                    && (wx < c.x1 || wx > c.x2)
                {
                    continue;
                }
                let i = tile.idx(lcx * 16 + x, ly, lcz * 16 + z);
                let s = tile.blocks[i];
                if s == AIR {
                    continue;
                }
                let b = &baked[s as usize];
                if b.quads.is_empty() && b.fluid == Fluid::None {
                    continue;
                }
                let own_vis = !cave_cull || tile.vis(i);
                let resolve = |t: Option<(u32, crate::biome::TintKind)>, fallback: u32| -> u32 {
                    match (t, tints) {
                        (Some((tpl, k)), Some(tc)) => *tc.map.get(&(tpl, tile.tint_color(tc.colors, k, wx, wy, wz, tc.radius, tc.step))).unwrap_or(&fallback),
                        _ => fallback,
                    }
                };
                let ox = x as f32;
                let oy = wy as f32;
                let oz = z as f32;
                let is_detail = detail.is_some_and(|d| d.get(s as usize).copied().unwrap_or(false));
                for q in select_variant(b, wx, wy, wz) {
                    if let Some(d) = q.cull {
                        let (dx, dy, dz) = d.offset();
                        let (nb, nvis) = below(cell(wx + dx, wy + dy, wz + dz));
                        match nb {
                            None => continue,
                            Some(nb) => {
                                if nb.full_opaque[d.opposite() as usize] {
                                    continue;
                                }
                                if b.self_cull && nb.name_id == b.name_id && nb.full_geom[d.opposite() as usize] {
                                    continue;
                                }
                                if cave_cull && !nvis {
                                    continue;
                                }
                            }
                        }
                    } else if !own_vis {
                        continue;
                    }
                    // Coincident opposing faces hide each other (pane/bars joints, stacked
                    // posts, chains...): the neighbour has a quad with the same footprint on
                    // the touching side.
                    if let Some((d, fp)) = q.boundary {
                        let (dx, dy, dz) = d.offset();
                        if let Cell::Block(ns, _) = cell(wx + dx, wy + dy, wz + dz) {
                            let nb = &baked[ns as usize];
                            let same = nb.name_id == b.name_id && b.join_same;
                            if nb.side_faces[d.opposite() as usize].iter().any(|(f, opaque)| *f == fp && (*opaque || same)) {
                                continue;
                            }
                        }
                    }
                    if detail.is_some() {
                        let pos = q.pos.map(|p| [p[0] + ox, p[1] + oy, p[2] + oz]);
                        let d = crate::splat::DetailQuad { pos, mat: resolve(q.tint, q.mat) };
                        if is_detail {
                            dq.push(d);
                        } else {
                            sq.push(([wx, wy, wz], d));
                        }
                    }
                    if greedy && let Some(mi) = q.merge {
                        gm.push(resolve(q.tint, q.mat), mi, [x as i32, wy, z as i32]);
                        continue;
                    }
                    let mut pos = q.pos;
                    for p in &mut pos {
                        p[0] += ox;
                        p[1] += oy;
                        p[2] += oz;
                    }
                    out.entry(resolve(q.tint, q.mat)).or_default().add(pos, q.uv, q.normal);
                }
                if b.fluid != Fluid::None {
                    let same = |c: Cell| matches!(c, Cell::Block(s, _) if baked[s as usize].fluid == b.fluid);
                    let above_same = same(cell(wx, wy + 1, wz));
                    let fluid_mat = resolve(b.fluid_tint, b.fluid_mat);
                    let h = if above_same { 16.0 } else { FLUID_TOP * 16.0 };
                    for d in Dir::ALL {
                        let (dx, dy, dz) = d.offset();
                        let c = cell(wx + dx, wy + dy, wz + dz);
                        if same(c) {
                            continue;
                        }
                        let (nb, nvis) = below(c);
                        let Some(nb) = nb else { continue };
                        if d == Dir::Up {
                            if cave_cull && !(nvis || own_vis) {
                                continue;
                            }
                        } else {
                            if nb.full_opaque[d.opposite() as usize] {
                                continue;
                            }
                            if cave_cull && !nvis {
                                continue;
                            }
                        }
                        let (f, t) = ([0.0, 0.0, 0.0], [16.0, h, 16.0]);
                        let corners = face_corners(d, f, t);
                        let uvr = default_uv(d, f, t);
                        let uvl = [[uvr[0], uvr[1]], [uvr[0], uvr[3]], [uvr[2], uvr[3]], [uvr[2], uvr[1]]];
                        let mut pos = [[0f32; 3]; 4];
                        let mut st = [[0f32; 2]; 4];
                        for k in 0..4 {
                            pos[k] = [ox + corners[k][0] / 16.0, oy + corners[k][1] / 16.0, oz + corners[k][2] / 16.0];
                            st[k] = [uvl[k][0] / 16.0, 1.0 - uvl[k][1] / 16.0];
                        }
                        if greedy {
                            let local: [[f32; 3]; 4] = std::array::from_fn(|k| corners[k].map(|v| v / 16.0));
                            if let Some(mi) = crate::greedy::merge_info(&local, &st, d.vec()) {
                                gm.push(fluid_mat, mi, [x as i32, wy, z as i32]);
                                continue;
                            }
                        }
                        out.entry(fluid_mat).or_default().add(pos, st, d.vec());
                    }
                }
            }
        }
    }
    for (p, mat, quads) in extras {
        let [wx, wy, wz] = *p;
        if let Some(c) = clip
            && (wx < c.x1 || wx > c.x2 || wz < c.z1 || wz > c.z2)
        {
            continue;
        }
        if cave_cull && let Cell::Block(_, false) = tile.cell(wx, wy, wz) {
            continue;
        }
        let o = [(wx - cx * 16) as f32, wy as f32, (wz - cz * 16) as f32];
        for (pos, uv) in quads {
            let pos = pos.map(|v| [v[0] + o[0], v[1] + o[1], v[2] + o[2]]);
            let e1 = [pos[1][0] - pos[0][0], pos[1][1] - pos[0][1], pos[1][2] - pos[0][2]];
            let e2 = [pos[3][0] - pos[0][0], pos[3][1] - pos[0][1], pos[3][2] - pos[0][2]];
            let n = [e1[1] * e2[2] - e1[2] * e2[1], e1[2] * e2[0] - e1[0] * e2[2], e1[0] * e2[1] - e1[1] * e2[0]];
            let l = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            if l < 1e-12 {
                continue;
            }
            out.entry(*mat).or_default().add(pos, *uv, [n[0] / l, n[1] / l, n[2] / l]);
        }
    }
    gm.flush(&mut out);
    (out, dq, sq)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cube(opaque: bool, name_id: u32) -> Baked {
        let mut quads = Vec::new();
        for d in Dir::ALL {
            let c = face_corners(d, [0.0; 3], [16.0; 3]);
            let pos = c.map(|p| [p[0] / 16.0, p[1] / 16.0, p[2] / 16.0]);
            let uv = [[0.0, 1.0], [0.0, 0.0], [1.0, 0.0], [1.0, 1.0]];
            let merge = crate::greedy::merge_info(&pos, &uv, d.vec());
            quads.push(crate::model::Quad { pos, uv, normal: d.vec(), mat: 1, cull: Some(d), merge, boundary: crate::model::boundary_of(&pos, d.vec()), tint: None });
        }
        let mut side_faces: [Vec<([u16; 4], bool)>; 6] = Default::default();
        for q in &quads {
            if let Some((d, fp)) = q.boundary {
                side_faces[d as usize].push((fp, opaque));
            }
        }
        Baked {
            side_faces,
            join_same: true,
            tint_tpls: vec![],
            fluid_tint: None,
            variant_quads: vec![],
            quads,
            full_opaque: [opaque; 6],
            full_geom: [true; 6],
            opaque,
            fluid: Fluid::None,
            fluid_mat: 0,
            self_cull: false,
            name_id,
            no_geometry: false,
        }
    }
    fn air() -> Baked {
        Baked {
            quads: vec![],
            full_opaque: [false; 6],
            full_geom: [false; 6],
            opaque: false,
            fluid: Fluid::None,
            fluid_mat: 0,
            self_cull: false,
            name_id: 0,
            no_geometry: false,
            side_faces: Default::default(),
            join_same: true,
            tint_tpls: vec![],
            fluid_tint: None,
            variant_quads: vec![],
        }
    }

    fn quads(m: &BTreeMap<u32, MeshBuf>) -> usize {
        m.values().map(|b| b.quads).sum()
    }

    /// Two chunks side by side, a stone wall spanning the chunk border at x = 15|16.
    #[test]
    fn culling_across_chunk_border() {
        let baked = vec![air(), cube(true, 1)];
        let mut t = Tile::new(0, 0, 2, 1, 0, 16);
        for (x, y, z) in [(15, 5, 5), (16, 5, 5)] {
            let i = t.idx(x, y, z);
            t.blocks[i] = 1;
        }
        t.mark_all_visible();
        let a = mesh_chunk(&t, &baked, 0, 0, None, false, false, false, None, &[]);
        let b = mesh_chunk(&t, &baked, 1, 0, None, false, false, false, None, &[]);
        // Each block loses exactly the face shared across the border.
        assert_eq!(quads(&a), 5);
        assert_eq!(quads(&b), 5);
        // The remaining east face of the left block is absent: no point at local x=16 on the left.
        let left = &a[&1];
        assert!(left.points.iter().all(|p| p[0] <= 16.0));
        assert!(!left.normals.iter().any(|n| n[0] > 0.5), "east face at border must be culled");
    }

    /// Neighbour across a region border (chunk 31 -> 32) is handled the same way since the
    /// tile spans both regions.
    #[test]
    fn culling_across_region_border() {
        let baked = vec![air(), cube(true, 1)];
        let mut t = Tile::new(31, 0, 2, 1, -64, 16);
        let i = t.idx(15, 3, 0);
        t.blocks[i] = 1;
        let j = t.idx(16, 3, 0);
        t.blocks[j] = 1;
        t.mark_all_visible();
        assert_eq!(quads(&mesh_chunk(&t, &baked, 31, 0, None, false, false, false, None, &[])), 5);
        assert_eq!(quads(&mesh_chunk(&t, &baked, 32, 0, None, false, false, false, None, &[])), 5);
    }

    #[test]
    fn transparent_neighbour_keeps_face() {
        let baked = vec![air(), cube(true, 1), cube(false, 2)];
        let mut t = Tile::new(0, 0, 1, 1, 0, 16);
        let a = t.idx(4, 4, 4);
        t.blocks[a] = 1;
        let b = t.idx(5, 4, 4);
        t.blocks[b] = 2; // leaves-like
        t.mark_all_visible();
        // stone: 6 faces (leaves don't hide it); leaves: 5 (west face hidden by stone).
        assert_eq!(quads(&mesh_chunk(&t, &baked, 0, 0, None, false, false, false, None, &[])), 11);
    }

    #[test]
    fn bottom_of_world_is_culled() {
        let baked = vec![air(), cube(true, 1)];
        let mut t = Tile::new(0, 0, 1, 1, -64, 16);
        let i = t.idx(0, 0, 0);
        t.blocks[i] = 1;
        t.mark_all_visible();
        assert_eq!(quads(&mesh_chunk(&t, &baked, 0, 0, None, false, false, false, None, &[])), 5);
    }

    #[test]
    fn missing_neighbour_chunk_counts_as_air() {
        let baked = vec![air(), cube(true, 1)];
        // single chunk tile: block at x=15 has its east neighbour outside the tile.
        let mut t = Tile::new(0, 0, 1, 1, 0, 16);
        let i = t.idx(15, 2, 2);
        t.blocks[i] = 1;
        t.mark_all_visible();
        assert_eq!(quads(&mesh_chunk(&t, &baked, 0, 0, None, false, false, false, None, &[])), 6);
    }

    /// A sealed air pocket inside solid stone produces no faces with cave culling.
    #[test]
    fn sealed_cave_is_culled() {
        let baked = vec![air(), cube(true, 1)];
        let mut t = Tile::new(0, 0, 3, 3, 0, 32);
        // Fill y 0..20 with stone everywhere, carve a pocket in the middle chunk.
        for y in 0..20 {
            for z in 0..48 {
                for x in 0..48 {
                    let i = t.idx(x, y, z);
                    t.blocks[i] = 1;
                }
            }
        }
        for (x, y, z) in [(24, 8, 24), (25, 8, 24), (24, 9, 24)] {
            let i = t.idx(x, y, z);
            t.blocks[i] = 0;
        }
        let opaque: Vec<bool> = baked.iter().map(|b| b.opaque).collect();
        t.flood(&opaque, false, None);
        let m = mesh_chunk(&t, &baked, 1, 1, None, true, false, false, None, &[]);
        // Only the top surface of the middle chunk remains: 16*16 faces.
        assert_eq!(quads(&m), 256);
        // Without cave culling the pocket walls appear.
        let m2 = mesh_chunk(&t, &baked, 1, 1, None, false, false, false, None, &[]);
        assert!(quads(&m2) > 256);
    }

    #[test]
    fn clip_restricts_blocks() {
        let baked = vec![air(), cube(true, 1)];
        let mut t = Tile::new(0, 0, 1, 1, 0, 16);
        for x in 0..16 {
            let i = t.idx(x, 0, 0);
            t.blocks[i] = 1;
        }
        t.mark_all_visible();
        let m = mesh_chunk(&t, &baked, 0, 0, Some(Clip { x1: 4, z1: 0, x2: 7, z2: 0 }), false, false, false, None, &[]);
        let (lo, hi) = m[&1].extent();
        assert_eq!((lo[0], hi[0]), (4.0, 8.0));
    }

    /// Closed edges: a 4-wide stone slab clipped from a larger solid area gets side walls
    /// (cross-section) and a floor; open mode leaves only the top.
    #[test]
    fn closed_edges_cap_the_cut() {
        let baked = vec![air(), cube(true, 1)];
        let mut t = Tile::new(0, 0, 1, 1, 0, 16);
        for y in 0..4 {
            for z in 0..16 {
                for x in 0..16 {
                    let i = t.idx(x, y, z);
                    t.blocks[i] = 1;
                }
            }
        }
        let opaque: Vec<bool> = baked.iter().map(|b| b.opaque).collect();
        let clip = Clip { x1: 4, z1: 4, x2: 7, z2: 7 };
        t.flood(&opaque, false, Some(clip));
        let open = mesh_chunk(&t, &baked, 0, 0, Some(clip), true, false, false, None, &[]);
        assert_eq!(quads(&open), 16); // top only
        let closed = mesh_chunk(&t, &baked, 0, 0, Some(clip), true, true, false, None, &[]);
        // top 16 + bottom 16 + 4 sides * 4 wide * 4 high
        assert_eq!(quads(&closed), 16 + 16 + 64);
        let (lo, hi) = closed[&1].extent();
        assert_eq!((lo[0], hi[0], lo[2], hi[2]), (4.0, 8.0, 4.0, 8.0));
    }

    /// A sealed cave that touches the export edge becomes visible through the closed side
    /// wall, so its faces must be kept; one that doesn't touch it stays culled.
    #[test]
    fn edge_seeds_keep_caves_cut_by_the_edge() {
        let baked = [air(), cube(true, 1)];
        let mut t = Tile::new(0, 0, 1, 1, 0, 16);
        for y in 0..10 {
            for z in 0..16 {
                for x in 0..16 {
                    let i = t.idx(x, y, z);
                    t.blocks[i] = 1;
                }
            }
        }
        let i = t.idx(2, 5, 5);
        t.blocks[i] = 0; // pocket on the clip edge x=2
        let j = t.idx(8, 5, 8);
        t.blocks[j] = 0; // pocket in the interior
        let opaque: Vec<bool> = baked.iter().map(|b| b.opaque).collect();
        let clip = Clip { x1: 2, z1: 2, x2: 13, z2: 13 };
        t.flood(&opaque, false, Some(clip));
        let i = t.idx(2, 5, 5);
        let j = t.idx(8, 5, 8);
        assert!(t.vis(i));
        assert!(!t.vis(j));
    }

    #[test]
    fn closed_water_gets_side_walls() {
        let mut water = air();
        water.fluid = Fluid::Water;
        water.fluid_mat = 7;
        water.name_id = 9;
        let baked = vec![air(), cube(true, 1), water];
        let mut t = Tile::new(0, 0, 1, 1, 0, 16);
        for z in 0..16 {
            for x in 0..16 {
                let i = t.idx(x, 0, z);
                t.blocks[i] = 1;
                let i = t.idx(x, 1, z);
                t.blocks[i] = 2;
            }
        }
        t.mark_all_visible();
        let clip = Clip { x1: 4, z1: 4, x2: 7, z2: 7 };
        let open = mesh_chunk(&t, &baked, 0, 0, Some(clip), false, false, false, None, &[]);
        assert_eq!(open[&7].quads, 16); // water top only
        let closed = mesh_chunk(&t, &baked, 0, 0, Some(clip), false, true, false, None, &[]);
        assert_eq!(closed[&7].quads, 16 + 16); // top + 4 sides * 4
    }

    #[test]
    fn greedy_floor_becomes_six_quads() {
        let baked = vec![air(), cube(true, 1)];
        let mut t = Tile::new(0, 0, 1, 1, 0, 16);
        for z in 0..16 {
            for x in 0..16 {
                let i = t.idx(x, 5, z);
                t.blocks[i] = 1;
            }
        }
        t.mark_all_visible();
        let plain = mesh_chunk(&t, &baked, 0, 0, None, false, false, false, None, &[]);
        assert_eq!(quads(&plain), 256 * 2 + 64);
        let g = mesh_chunk(&t, &baked, 0, 0, None, false, false, true, None, &[]);
        assert_eq!(quads(&g), 6);
        let (lo, hi) = g[&1].extent();
        assert_eq!((lo, hi), ([0.0, 5.0, 0.0], [16.0, 6.0, 16.0]));
    }

    /// A translucent 2x2 px post (like a glass pane post). Its up/down faces have no cullface.
    fn post(name_id: u32) -> Baked {
        let mut quads = Vec::new();
        for d in Dir::ALL {
            let c = face_corners(d, [7.0, 0.0, 7.0], [9.0, 16.0, 9.0]);
            let pos = c.map(|p| [p[0] / 16.0, p[1] / 16.0, p[2] / 16.0]);
            let uv = [[0.0, 1.0], [0.0, 0.0], [1.0, 0.0], [1.0, 1.0]];
            let boundary = crate::model::boundary_of(&pos, d.vec());
            quads.push(crate::model::Quad { pos, uv, normal: d.vec(), mat: 3, cull: None, merge: None, boundary, tint: None });
        }
        let mut b = air();
        for q in &quads {
            if let Some((d, fp)) = q.boundary {
                b.side_faces[d as usize].push((fp, false));
            }
        }
        b.quads = quads;
        b.name_id = name_id;
        b
    }

    #[test]
    fn stacked_posts_drop_inner_faces() {
        let baked = vec![air(), post(5), post(6)];
        let mut t = Tile::new(0, 0, 1, 1, 0, 16);
        for y in 2..5 {
            let i = t.idx(3, y, 3);
            t.blocks[i] = 1;
        }
        let i = t.idx(3, 5, 3);
        t.blocks[i] = 2; // different block type on top
        t.mark_all_visible();
        let m = mesh_chunk(&t, &baked, 0, 0, None, false, false, false, None, &[]);
        // 4 posts x 4 sides; caps: bottom of y=2, top of y=4 and bottom of y=5 (different type
        // and translucent, so both stay), top of y=5. Inner y2|y3 and y3|y4 pairs are gone.
        assert_eq!(m[&3].quads, 16 + 4);
    }

    /// A block's top and side faces share an edge but must not share vertices: averaging the
    /// normals per point (what smooth-shading renderers do) has to give the exact face normals.
    #[test]
    fn faces_with_different_normals_do_not_share_points() {
        let mut m = MeshBuf::default();
        for d in [Dir::Up, Dir::North, Dir::East] {
            let c = face_corners(d, [0.0; 3], [16.0; 3]).map(|p| p.map(|v| v / 16.0));
            m.add(c, [[0.0; 2]; 4], d.vec());
        }
        // a second, coplanar top face next to the first shares its edge points (same normal)
        let c = face_corners(Dir::Up, [16.0, 0.0, 0.0], [32.0, 16.0, 16.0]).map(|p| p.map(|v| v / 16.0));
        m.add(c, [[0.0; 2]; 4], Dir::Up.vec());
        assert_eq!(m.points.len(), 4 * 3 + 2, "3 faces x 4 corners, + 2 new for the coplanar neighbour");
        let mut acc = vec![[0f32; 3]; m.points.len()];
        for q in 0..m.quads {
            let n = m.normals[m.ni[q] as usize];
            for c in 0..4 {
                let a = &mut acc[m.fvi[q * 4 + c] as usize];
                for i in 0..3 {
                    a[i] += n[i];
                }
            }
        }
        for q in 0..m.quads {
            let n = m.normals[m.ni[q] as usize];
            for c in 0..4 {
                let a = acc[m.fvi[q * 4 + c] as usize];
                let l = (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt();
                assert!((a[0] / l - n[0]).abs() < 1e-6 && (a[1] / l - n[1]).abs() < 1e-6 && (a[2] / l - n[2]).abs() < 1e-6);
            }
        }
    }

    /// Merging chunk meshes into a tile: same quads, translated, shared points deduplicated.
    #[test]
    fn append_translates_and_merges() {
        let mut a = MeshBuf::default();
        let c = face_corners(Dir::Up, [0.0; 3], [16.0; 3]).map(|p| p.map(|v| v / 16.0));
        a.add(c, [[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [1.0, 0.0]], Dir::Up.vec());
        let mut t = MeshBuf::default();
        t.append(&a, [0.0; 3]);
        t.append(&a, [1.0, 0.0, 0.0]);
        assert_eq!(t.quads, 2);
        assert_eq!(t.points.len(), 6, "the shared edge is merged");
        let (lo, hi) = t.extent();
        assert_eq!((lo, hi), ([0.0, 1.0, 0.0], [2.0, 1.0, 1.0]));
        assert_eq!(t.st.len(), 4);
    }

    #[test]
    fn deterministic_weighted_variant_selection() {
        let mut b = cube(true, 1);
        let mut q2 = b.quads.clone();
        for q in &mut q2 {
            q.mat = 99;
        }
        b.variant_quads = vec![(1, b.quads.clone()), (3, q2)];
        let baked = vec![air(), b];
        let mut t = Tile::new(0, 0, 1, 1, 0, 16);
        for x in 0..8 {
            let i = t.idx(x, 5, 0);
            t.blocks[i] = 1;
        }
        t.mark_all_visible();
        let m1 = mesh_chunk(&t, &baked, 0, 0, None, false, false, false, None, &[]);
        let m2 = mesh_chunk(&t, &baked, 0, 0, None, false, false, false, None, &[]);
        // 100% deterministic across runs
        assert_eq!(m1.get(&1).map(|m| m.quads), m2.get(&1).map(|m| m.quads));
        assert_eq!(m1.get(&99).map(|m| m.quads), m2.get(&99).map(|m| m.quads));
        assert!(m1.contains_key(&1) && m1.contains_key(&99), "both weighted variants selected across positions");
    }
}
