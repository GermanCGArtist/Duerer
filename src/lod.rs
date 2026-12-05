//! Level-of-detail meshes: the chunk re-voxelised at f×f×f blocks per cell (f = 2, 4, 8).
//!
//! Each coarse cell is classified from the blocks inside the export box:
//!   * filled ("structural" blocks with at least one full side, plus fluids) >= 3/8 of the cell,
//!   * solid vs fluid by majority,
//!   * representative block = most common block of the topmost solid layer (grass stays grass).
//!
//! Faces use the representative's materials per direction (logs keep bark sides / ring tops),
//! with biome tints and emission resolved like the full mesh, one texture tile per original block
//! (UVs scaled by f, repeat-wrapped), culled against opaque coarse neighbours and coarse cave
//! visibility, greedy-merged, and clamped to the export box so bounding boxes stay exact.
//!
//! TODO(lod-points): a point LOD (one point per surface column) for very distant chunks.

use crate::biome::TintKind;
use crate::greedy::{Greedy, merge_info};
use crate::mesh::{Cell, Clip, MeshBuf, Tile, TintCtx};
use crate::model::{Baked, Dir, Fluid, default_uv, face_corners};
use crate::registry::AIR;
use crate::textures::{MatKind, Materials};
use std::collections::BTreeMap;

pub const FACTORS: [i32; 3] = [2, 4, 8];
pub const NAMES: [&str; 4] = ["full", "lod1", "lod2", "lod3"];

/// Per block state: material (+ biome tint template) the LOD uses for each face direction.
pub type LodMats = [Option<(u32, Option<(u32, TintKind)>)>; 6];

/// Pick, for each direction, the largest quad facing that way (else the largest quad overall).
pub fn lod_mats(b: &Baked) -> Option<LodMats> {
    if b.quads.is_empty() {
        return None;
    }
    let area = |q: &crate::model::Quad| {
        let e1 = [q.pos[1][0] - q.pos[0][0], q.pos[1][1] - q.pos[0][1], q.pos[1][2] - q.pos[0][2]];
        let e2 = [q.pos[3][0] - q.pos[0][0], q.pos[3][1] - q.pos[0][1], q.pos[3][2] - q.pos[0][2]];
        let c = [e1[1] * e2[2] - e1[2] * e2[1], e1[2] * e2[0] - e1[0] * e2[2], e1[0] * e2[1] - e1[1] * e2[0]];
        (c[0] * c[0] + c[1] * c[1] + c[2] * c[2]).sqrt()
    };
    let largest = b.quads.iter().max_by(|a, c| area(a).total_cmp(&area(c)))?;
    let mut out: LodMats = [None; 6];
    for d in Dir::ALL {
        let v = d.vec();
        let best = b.quads.iter().filter(|q| q.normal[0] * v[0] + q.normal[1] * v[1] + q.normal[2] * v[2] > 0.9).max_by(|a, c| area(a).total_cmp(&area(c))).unwrap_or(largest);
        out[d as usize] = Some((best.mat, best.tint));
    }
    Some(out)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Air,
    Solid,
    Fluid,
}

#[derive(Clone, Copy)]
struct Coarse {
    class: Class,
    /// representative block state (Solid) or fluid block state (Fluid)
    rep: u16,
    /// representative block position (for biome tints)
    at: [i32; 3],
    opaque: bool,
    /// any block of the cell reachable from the sky (cave culling)
    vis: bool,
    /// Fluid cells: world y of the real water surface (top fluid block + 14/16, or the cell top
    /// when the water continues above), so LOD water lines up with full-detail water.
    fluid_top: f32,
    /// Air cell that contains solid blocks below the fill/wall thresholds (thin trunks, poles,
    /// single blocks): the coarse mesh loses them, splat LODs turn them into Gaussians.
    dropped: bool,
}

const AIR_CELL: Coarse = Coarse { class: Class::Air, rep: AIR, at: [0; 3], opaque: false, vis: true, fluid_top: 0.0, dropped: false };

/// Tall blocks without a full side that still form walls: glass panes, iron bars, fences, walls.
/// (Plants have no cullface; carpets, rails and plates are flat.)
fn thin(b: &Baked) -> bool {
    if b.quads.is_empty() || !b.quads.iter().any(|q| q.cull.is_some()) {
        return false;
    }
    let (lo, hi) = b.quads.iter().flat_map(|q| q.pos.iter()).fold((f32::MAX, f32::MIN), |(l, h), p| (l.min(p[1]), h.max(p[1])));
    hi - lo >= 0.75
}

fn structural(b: &Baked) -> bool {
    !b.quads.is_empty() && b.full_geom.iter().any(|&g| g)
}

/// Per-tile lookup data for LOD classification, built once per tile.
pub struct LodCtx<'a> {
    pub lm: &'a [Option<LodMats>],
    /// per state: 0 = neither, 1 = fluid, 2 = solid candidate (structural with LOD materials)
    kind: Vec<u8>,
    /// per state: all LOD face materials opaque
    rep_opaque: Vec<bool>,
    /// per tile column (x + z * dx): highest y of any non-air block, i32::MIN if none
    top: Vec<i32>,
    /// per state: rank of its key (name + properties) for run-independent tie-breaks.
    /// (State ids depend on the parallel load order, so they must not decide ties.)
    rank: Vec<u32>,
}

impl<'a> LodCtx<'a> {
    #[cfg(test)] // tests; the exporter uses new_excluding
    pub fn new(tile: &Tile, baked: &[Baked], mats: &Materials, lm: &'a [Option<LodMats>], keys: &[String]) -> Self {
        Self::new_excluding(tile, baked, mats, lm, keys, None)
    }

    /// As `new`, but states marked in `exclude` (splat detail, see splat.rs) count as air for the
    /// coarse cells: the coarse levels re-voxelise only the bulk.
    pub fn new_excluding(tile: &Tile, baked: &[Baked], mats: &Materials, lm: &'a [Option<LodMats>], keys: &[String], exclude: Option<&[bool]>) -> Self {
        let mut order: Vec<usize> = (0..keys.len()).collect();
        order.sort_by(|&a, &b| keys[a].cmp(&keys[b]));
        let mut rank = vec![0u32; keys.len()];
        for (r, &i) in order.iter().enumerate() {
            rank[i] = r as u32;
        }
        let kind = baked
            .iter()
            .zip(lm)
            .enumerate()
            .map(|(i, (b, m))| {
                if exclude.is_some_and(|e| e.get(i).copied().unwrap_or(false)) {
                    0
                } else if structural(b) && m.is_some() {
                    2
                } else if thin(b) && m.is_some() {
                    3
                } else if b.fluid != Fluid::None {
                    1
                } else {
                    0
                }
            })
            .collect();
        let rep_opaque = lm.iter().map(|m| m.map(|m| m.iter().flatten().all(|(mat, _)| mats.kind(*mat) == MatKind::Opaque)).unwrap_or(false)).collect();
        let (dx, dz, h) = (tile.dx, tile.dz, tile.height);
        let top = (0..dx * dz)
            .map(|c| {
                let (x, z) = (c % dx, c / dx);
                (0..h).rev().find(|&y| tile.blocks[tile.idx(x, y, z)] != AIR).map(|y| tile.min_y + y as i32).unwrap_or(i32::MIN)
            })
            .collect();
        LodCtx { lm, kind, rep_opaque, top, rank }
    }

    /// Lowest terrain top among the columns x0..x1, z0..z1 (inclusive ranges, world coords).
    fn min_top(&self, tile: &Tile, x0: i32, x1: i32, z0: i32, z1: i32) -> i32 {
        let mut m = i32::MAX;
        for z in z0..=z1 {
            for x in x0..=x1 {
                let (lx, lz) = (x - tile.cx0 * 16, z - tile.cz0 * 16);
                if lx < 0 || lz < 0 || lx as usize >= tile.dx || lz as usize >= tile.dz {
                    continue;
                }
                m = m.min(self.top[lz as usize * tile.dx + lx as usize]);
            }
        }
        m
    }

    /// Highest non-air block over the f x f footprint at world (x0, z0).
    fn max_top(&self, tile: &Tile, x0: i32, z0: i32, f: i32) -> i32 {
        let mut m = i32::MIN;
        for z in z0..z0 + f {
            let lz = z - tile.cz0 * 16;
            if lz < 0 || lz as usize >= tile.dz {
                continue;
            }
            for x in x0..x0 + f {
                let lx = x - tile.cx0 * 16;
                if lx < 0 || lx as usize >= tile.dx {
                    continue;
                }
                m = m.max(self.top[lz as usize * tile.dx + lx as usize]);
            }
        }
        m
    }
}

#[allow(clippy::too_many_arguments)]
fn classify(tile: &Tile, ctx: &LodCtx, x0: i32, y0: i32, z0: i32, f: i32, clip: Option<Clip>, closed: bool) -> Coarse {
    let in_clip = |x: i32, z: i32| clip.is_none_or(|c| x >= c.x1 && x <= c.x2 && z >= c.z1 && z <= c.z2);
    // Fast path: the whole cell is above every block of its footprint -> air, visible from the sky
    // (exactly what the per-block loop would conclude).
    if y0 > ctx.max_top(tile, x0, z0, f) && y0 >= tile.min_y {
        let any = (z0..z0 + f).any(|z| (x0..x0 + f).any(|x| in_clip(x, z)));
        return if any { AIR_CELL } else { Coarse { vis: closed, ..AIR_CELL } };
    }
    let (mut solid, mut fluid, mut total) = (0i32, 0i32, 0i32);
    let mut vis = false;
    // side projections of solid/thin blocks (bit = row * f + column) and fluid columns
    let (mut proj_x, mut proj_z, mut fcols) = (0u64, 0u64, 0u64);
    let mut top_fluid = i32::MIN;
    let mut fluid_rep = AIR;
    // top solid layer, in scan order, without allocating (at most f*f = 64 entries)
    let mut top = [(0u16, [0i32; 3]); 64];
    let mut nt = 0usize;
    let mut top_y = i32::MIN;
    for y in y0..y0 + f {
        for z in z0..z0 + f {
            for x in x0..x0 + f {
                if !in_clip(x, z) {
                    continue;
                }
                let (s, v) = match tile.cell(x, y, z) {
                    Cell::Below => continue,
                    Cell::Block(s, v) => (s, v),
                };
                total += 1;
                vis |= v;
                let (lx, ly, lz) = ((x - x0) as u32, (y - y0) as u32, (z - z0) as u32);
                match ctx.kind[s as usize] {
                    1 => {
                        fluid += 1;
                        fluid_rep = s;
                        fcols |= 1 << (lz * f as u32 + lx);
                        top_fluid = top_fluid.max(y);
                    }
                    2 | 3 => {
                        solid += 1;
                        proj_x |= 1 << (ly * f as u32 + lz);
                        proj_z |= 1 << (ly * f as u32 + lx);
                        if y > top_y {
                            top_y = y;
                            nt = 0;
                        }
                        if y == top_y {
                            top[nt] = (s, [x, y, z]);
                            nt += 1;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    if total == 0 {
        return Coarse { vis: closed, ..AIR_CELL };
    }
    let area = (f * f) as u32;
    // water surface: at least half the columns hold fluid and it lies above the solids
    let water = fcols.count_ones() * 2 >= area && top_fluid >= top_y;
    let volume = (solid + fluid) * 8 >= total * 3;
    // one-block-thick walls (glass, panes): keep the cell if they cover half of its side view
    let wall = proj_x.count_ones() * 2 >= area || proj_z.count_ones() * 2 >= area;
    if water || (volume && solid == 0) {
        let continues = top_fluid == y0 + f - 1 && matches!(tile.cell(x0, y0 + f, z0), Cell::Block(s, _) if ctx.kind[s as usize] == 1);
        let fluid_top = if continues { (y0 + f) as f32 } else { top_fluid as f32 + crate::mesh::FLUID_TOP };
        return Coarse { class: Class::Fluid, rep: fluid_rep, at: [x0, y0, z0], opaque: false, vis, fluid_top, dropped: false };
    }
    if !(volume || wall) || nt == 0 {
        return Coarse { vis, dropped: solid > 0, ..AIR_CELL };
    }
    // most common state of the top layer; ties -> smallest key rank; position = first in scan order
    let top = &top[..nt];
    let mut best = (top[0].0, top[0].1, 0usize);
    for (i, &(st, pos)) in top.iter().enumerate() {
        if top[..i].iter().any(|t| t.0 == st) {
            continue; // counted with its first occurrence
        }
        let n = top.iter().filter(|t| t.0 == st).count();
        if n > best.2 || (n == best.2 && ctx.rank[st as usize] < ctx.rank[best.0 as usize]) {
            best = (st, pos, n);
        }
    }
    let rep = best.0;
    Coarse { class: Class::Solid, rep, at: best.1, opaque: ctx.rep_opaque[rep as usize], vis, fluid_top: 0.0, dropped: false }
}

/// Unit face in block-local coordinates with the game's default UVs (one texture tile).
pub fn unit_face(d: Dir) -> ([[f32; 3]; 4], [[f32; 2]; 4]) {
    let (f, t) = ([0.0; 3], [16.0; 3]);
    let c = face_corners(d, f, t);
    let uv = default_uv(d, f, t);
    let uvl = [[uv[0], uv[1]], [uv[0], uv[3]], [uv[2], uv[3]], [uv[2], uv[1]]];
    (c.map(|p| p.map(|v| v / 16.0)), uvl.map(|u| [u[0] / 16.0, 1.0 - u[1] / 16.0]))
}

/// LOD mesh of one chunk at factor `f`.
#[allow(clippy::too_many_arguments)]
#[cfg(test)] // tests; the exporter calls mesh_chunk_lod_dropped
pub fn mesh_chunk_lod(
    tile: &Tile,
    baked: &[Baked],
    ctx: &LodCtx,
    cx: i32,
    cz: i32,
    f: i32,
    clip: Option<Clip>,
    cave_cull: bool,
    closed: bool,
    tints: Option<&TintCtx>,
) -> BTreeMap<u32, MeshBuf> {
    mesh_chunk_lod_cells(tile, baked, ctx, cx, cz, f, clip, cave_cull, closed, tints, false).0
}

/// Like `mesh_chunk_lod`, optionally also returning the coarse cells of the chunk (viewer cache:
/// the base of the coarser hierarchy). Cells: (world y of cell 0, cells indexed (y * n + z) * n + x).
#[allow(clippy::too_many_arguments)]
#[cfg(test)]
pub fn mesh_chunk_lod_cells(
    tile: &Tile,
    baked: &[Baked],
    ctx: &LodCtx,
    cx: i32,
    cz: i32,
    f: i32,
    clip: Option<Clip>,
    cave_cull: bool,
    closed: bool,
    tints: Option<&TintCtx>,
    want_cells: bool,
) -> (BTreeMap<u32, MeshBuf>, Option<(i32, Vec<crate::vcache::VCell>)>) {
    let (m, c, _) = mesh_chunk_lod_dropped(tile, baked, ctx, cx, cz, f, clip, cave_cull, closed, tints, want_cells);
    (m, c)
}

/// Like `mesh_chunk_lod_cells`, also returning the world origins of the chunk's *dropped* cells:
/// air cells that contain solid blocks the coarse mesh loses (see `Coarse::dropped`).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn mesh_chunk_lod_dropped(
    tile: &Tile,
    baked: &[Baked],
    ctx: &LodCtx,
    cx: i32,
    cz: i32,
    f: i32,
    clip: Option<Clip>,
    cave_cull: bool,
    closed: bool,
    tints: Option<&TintCtx>,
    want_cells: bool,
) -> (BTreeMap<u32, MeshBuf>, Option<(i32, Vec<crate::vcache::VCell>)>, Vec<[i32; 3]>) {
    let n = 16 / f;
    let ny = (tile.height as i32 + f - 1) / f;
    // coarse grid with a one-cell margin for neighbour lookups
    let (gx, gy, gz) = (n + 2, ny + 2, n + 2);
    let gi = |x: i32, y: i32, z: i32| ((y * gz + z) * gx + x) as usize;
    let mut grid = vec![AIR_CELL; (gx * gy * gz) as usize];
    for y in 0..gy {
        for z in 0..gz {
            for x in 0..gx {
                let (wx, wy, wz) = (cx * 16 + (x - 1) * f, tile.min_y + (y - 1) * f, cz * 16 + (z - 1) * f);
                let outside = closed && clip.is_some_and(|c| wx + f - 1 < c.x1 || wx > c.x2 || wz + f - 1 < c.z1 || wz > c.z2);
                grid[gi(x, y, z)] = if y == 0 {
                    // below the world: open in closed mode (bedrock floor visible), else hidden
                    Coarse { class: if closed { Class::Air } else { Class::Solid }, opaque: !closed, ..AIR_CELL }
                } else if outside {
                    AIR_CELL
                } else {
                    // open edges: like the full mesh, look at the real world beyond the box
                    classify(tile, ctx, wx, wy, wz, f, if closed { clip } else { None }, closed)
                };
            }
        }
    }
    let mut gm = Greedy::default();
    let mut out: BTreeMap<u32, MeshBuf> = BTreeMap::new();
    let tint = |t: Option<(u32, TintKind)>, fallback: u32, at: [i32; 3]| -> u32 {
        match (t, tints) {
            (Some((tpl, k)), Some(tc)) => *tc.map.get(&(tpl, tile.tint_color(tc.colors, k, at[0], at[1], at[2], tc.radius, tc.step))).unwrap_or(&fallback),
            _ => fallback,
        }
    };
    let cells = want_cells.then(|| {
        use crate::vcache::VCell;
        let m16 = |m: u32| m.min(u16::MAX as u32 - 1) as u16;
        let mut v = Vec::with_capacity((n * n * (gy - 2)) as usize);
        for y in 1..gy - 1 {
            for z in 1..gz - 1 {
                for x in 1..gx - 1 {
                    let c = grid[gi(x, y, z)];
                    v.push(match c.class {
                        Class::Air => VCell { vis: c.vis, ..VCell::default() },
                        Class::Fluid => {
                            let b = &baked[c.rep as usize];
                            let m = m16(tint(b.fluid_tint, b.fluid_mat, c.at));
                            VCell { class: 2, opaque: false, vis: c.vis, mats: [m; 3], fluid_top: c.fluid_top }
                        }
                        Class::Solid => {
                            let lm = ctx.lm[c.rep as usize];
                            let pick = |d: Dir| lm.and_then(|m| m[d as usize]).map(|(m, t)| m16(tint(t, m, c.at))).unwrap_or(u16::MAX);
                            VCell { class: 1, opaque: c.opaque, vis: c.vis, mats: [pick(Dir::Up), pick(Dir::North), pick(Dir::Down)], fluid_top: 0.0 }
                        }
                    });
                }
            }
        }
        (tile.min_y, v)
    });
    for y in 1..gy - 1 {
        for z in 1..gz - 1 {
            for x in 1..gx - 1 {
                let c = grid[gi(x, y, z)];
                if c.class == Class::Air {
                    continue;
                }
                for d in Dir::ALL {
                    let (dx, dy, dz) = d.offset();
                    let nb = grid[gi(x + dx, y + dy, z + dz)];
                    if c.class == Class::Fluid {
                        continue; // fluid faces are written exactly below
                    }
                    let mut show = match (c.class, nb.class) {
                        (_, Class::Air) => !cave_cull || nb.vis,
                        (Class::Solid, Class::Solid) => !nb.opaque && nb.rep != c.rep,
                        (Class::Solid, Class::Fluid) => !cave_cull || nb.vis,
                        (Class::Fluid, _) | (Class::Air, _) => false,
                    };
                    // Chunk border: the neighbouring chunk may be shown at another LOD level (or in
                    // full detail). Keep the side face wherever the real terrain next to it is lower
                    // than this cell, so different levels never leave a crack.
                    let border = (dx != 0 && (x + dx == 0 || x + dx == gx - 1)) || (dz != 0 && (z + dz == 0 || z + dz == gz - 1));
                    if !show && border && c.class == Class::Solid && nb.class == Class::Solid {
                        let (wx0, wy0, wz0) = (cx * 16 + (x - 1) * f, tile.min_y + (y - 1) * f, cz * 16 + (z - 1) * f);
                        let m = match d {
                            Dir::West => ctx.min_top(tile, cx * 16 - 1, cx * 16 - 1, wz0, wz0 + f - 1),
                            Dir::East => ctx.min_top(tile, cx * 16 + 16, cx * 16 + 16, wz0, wz0 + f - 1),
                            Dir::North => ctx.min_top(tile, wx0, wx0 + f - 1, cz * 16 - 1, cz * 16 - 1),
                            _ => ctx.min_top(tile, wx0, wx0 + f - 1, cz * 16 + 16, cz * 16 + 16),
                        };
                        show = m < wy0 + f - 1;
                    }
                    if !show {
                        continue;
                    }
                    let mat = match c.class {
                        Class::Fluid => {
                            let b = &baked[c.rep as usize];
                            tint(b.fluid_tint, b.fluid_mat, c.at)
                        }
                        _ => match ctx.lm[c.rep as usize].and_then(|m| m[d as usize]) {
                            Some((m, t)) => tint(t, m, c.at),
                            None => continue,
                        },
                    };
                    let (pos, st) = unit_face(d);
                    if let Some(mi) = merge_info(&pos, &st, d.vec()) {
                        gm.push(mat, mi, [x - 1, y - 1, z - 1]);
                    }
                }
            }
        }
    }
    let mut coarse = BTreeMap::new();
    gm.flush(&mut coarse);
    // coarse units -> chunk-local blocks, UVs x f (one tile per original block), clamp to the clip box
    let (lo_x, hi_x, lo_z, hi_z) = match clip {
        Some(c) => ((c.x1 - cx * 16) as f32, (c.x2 + 1 - cx * 16) as f32, (c.z1 - cz * 16) as f32, (c.z2 + 1 - cz * 16) as f32),
        None => (f32::MIN, f32::MAX, f32::MIN, f32::MAX),
    };
    let ff = f as f32;
    for (mat, m) in coarse {
        let buf = out.entry(mat).or_default();
        for q in 0..m.quads {
            let p: [[f32; 3]; 4] = std::array::from_fn(|i| {
                let v = m.points[m.fvi[q * 4 + i] as usize];
                [v[0] * ff, tile.min_y as f32 + v[1] * ff, v[2] * ff]
            });
            let s: [[f32; 2]; 4] = std::array::from_fn(|i| m.st[m.sti[q * 4 + i] as usize].map(|t| t * ff));
            let nrm = m.normals[m.ni[q] as usize];
            // affine UV map from corners 0,1,3 so clamped corners keep their texels
            let (o, e1, e2) = (p[0], [p[1][0] - p[0][0], p[1][1] - p[0][1], p[1][2] - p[0][2]], [p[3][0] - p[0][0], p[3][1] - p[0][1], p[3][2] - p[0][2]]);
            let (s1, s2) = ([s[1][0] - s[0][0], s[1][1] - s[0][1]], [s[3][0] - s[0][0], s[3][1] - s[0][1]]);
            let l1 = e1.iter().map(|v| v * v).sum::<f32>();
            let l2 = e2.iter().map(|v| v * v).sum::<f32>();
            let mut pc = p;
            for v in &mut pc {
                v[0] = v[0].clamp(lo_x, hi_x);
                v[2] = v[2].clamp(lo_z, hi_z);
            }
            let sc: [[f32; 2]; 4] = std::array::from_fn(|i| {
                let r = [pc[i][0] - o[0], pc[i][1] - o[1], pc[i][2] - o[2]];
                let a = (r[0] * e1[0] + r[1] * e1[1] + r[2] * e1[2]) / l1;
                let b = (r[0] * e2[0] + r[1] * e2[1] + r[2] * e2[2]) / l2;
                [s[0][0] + a * s1[0] + b * s2[0], s[0][1] + a * s1[1] + b * s2[1]]
            });
            // drop quads squeezed to nothing by the clamp
            let ex = [pc[1][0] - pc[0][0], pc[1][1] - pc[0][1], pc[1][2] - pc[0][2]];
            let ez = [pc[3][0] - pc[0][0], pc[3][1] - pc[0][1], pc[3][2] - pc[0][2]];
            let cr = [ex[1] * ez[2] - ex[2] * ez[1], ex[2] * ez[0] - ex[0] * ez[2], ex[0] * ez[1] - ex[1] * ez[0]];
            if cr.iter().map(|v| v * v).sum::<f32>() < 1e-8 {
                continue;
            }
            buf.add(pc, sc, nrm);
        }
    }
    // Fluid cells: exact faces at the real water level (not snapped to the coarse grid).
    for y in 1..gy - 1 {
        for z in 1..gz - 1 {
            for x in 1..gx - 1 {
                let c = grid[gi(x, y, z)];
                if c.class != Class::Fluid {
                    continue;
                }
                let b = &baked[c.rep as usize];
                let mat = tint(b.fluid_tint, b.fluid_mat, c.at);
                let (x0, z0) = (((x - 1) * f) as f32, ((z - 1) * f) as f32);
                let y0 = (tile.min_y + (y - 1) * f) as f32;
                let top = c.fluid_top.min(y0 + ff);
                for d in Dir::ALL {
                    if d == Dir::Down {
                        continue;
                    }
                    let (dx, dy, dz) = d.offset();
                    let nb = grid[gi(x + dx, y + dy, z + dz)];
                    let (lo, hi) = match d {
                        Dir::Up => {
                            if nb.class == Class::Fluid || (cave_cull && !nb.vis && nb.class == Class::Air) {
                                continue;
                            }
                            (top, top)
                        }
                        _ => {
                            let lo = match nb.class {
                                Class::Fluid => nb.fluid_top.max(y0),
                                Class::Solid if nb.opaque => continue,
                                Class::Air if cave_cull && !nb.vis => continue,
                                _ => y0,
                            };
                            (lo, top)
                        }
                    };
                    if d != Dir::Up && hi - lo < 1e-3 {
                        continue;
                    }
                    let from = [x0.clamp(lo_x, hi_x), if d == Dir::Up { top } else { lo }, z0.clamp(lo_z, hi_z)];
                    let to = [(x0 + ff).clamp(lo_x, hi_x), hi, (z0 + ff).clamp(lo_z, hi_z)];
                    let pos = face_corners(d, from, to);
                    let e1 = [pos[1][0] - pos[0][0], pos[1][1] - pos[0][1], pos[1][2] - pos[0][2]];
                    let e2 = [pos[3][0] - pos[0][0], pos[3][1] - pos[0][1], pos[3][2] - pos[0][2]];
                    let cr = [e1[1] * e2[2] - e1[2] * e2[1], e1[2] * e2[0] - e1[0] * e2[2], e1[0] * e2[1] - e1[1] * e2[0]];
                    if cr.iter().map(|v| v * v).sum::<f32>() < 1e-8 {
                        continue;
                    }
                    // one texture tile per block, from the position (repeat-wrapped)
                    let st = pos.map(|p| match d {
                        Dir::Up => [p[0], -p[2]],
                        Dir::North | Dir::South => [p[0], p[1]],
                        _ => [p[2], p[1]],
                    });
                    out.entry(mat).or_default().add(pos, st, d.vec());
                }
            }
        }
    }
    out.retain(|_, m| m.quads > 0);
    let mut dropped = Vec::new();
    for y in 1..gy - 1 {
        for z in 1..gz - 1 {
            for x in 1..gx - 1 {
                if grid[gi(x, y, z)].dropped {
                    dropped.push([cx * 16 + (x - 1) * f, tile.min_y + (y - 1) * f, cz * 16 + (z - 1) * f]);
                }
            }
        }
    }
    (out, cells, dropped)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cube(opaque: bool, mat: u32) -> Baked {
        let mut quads = Vec::new();
        for d in Dir::ALL {
            let (pos, uv) = unit_face(d);
            quads.push(crate::model::Quad { pos, uv, normal: d.vec(), mat, cull: Some(d), merge: merge_info(&pos, &uv, d.vec()), boundary: None, tint: None });
        }
        Baked {
            quads,
            full_opaque: [opaque; 6],
            full_geom: [true; 6],
            opaque,
            fluid: Fluid::None,
            fluid_mat: 0,
            self_cull: false,
            name_id: mat,
            no_geometry: false,
            side_faces: Default::default(),
            join_same: true,
            tint_tpls: vec![],
            fluid_tint: None,
            variant_quads: vec![],
        }
    }
    fn air() -> Baked {
        let mut a = cube(false, 0);
        a.quads.clear();
        a.full_geom = [false; 6];
        a
    }
    fn mats() -> Materials {
        let mut m = Materials::new(std::env::temp_dir(), 1);
        for k in ["air", "stone", "grass"] {
            m.flat(k, [0.5; 3], MatKind::Opaque);
        }
        m
    }
    fn quads(m: &BTreeMap<u32, MeshBuf>) -> usize {
        m.values().map(|b| b.quads).sum()
    }

    /// A 16x16 stone floor 4 blocks thick with a grass top layer: every LOD level is a single
    /// box (6 merged quads after greedy), the top uses the grass material, and the size matches.
    #[test]
    fn slab_of_terrain_at_all_factors() {
        let baked = vec![air(), cube(true, 1), cube(true, 2)];
        let m = mats();
        let lm: Vec<Option<LodMats>> = baked.iter().map(lod_mats).collect();
        let mut t = Tile::new(0, 0, 1, 1, 0, 32);
        for y in 0..8 {
            for z in 0..16 {
                for x in 0..16 {
                    let i = t.idx(x, y, z);
                    t.blocks[i] = if y == 7 { 2 } else { 1 };
                }
            }
        }
        t.mark_all_visible();
        for f in FACTORS {
            let out =
                mesh_chunk_lod(&t, &baked, &LodCtx::new(&t, &baked, &m, &lm, &(0..baked.len()).map(|i| i.to_string()).collect::<Vec<_>>()), 0, 0, f, None, false, false, None);
            let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
            for b in out.values() {
                let (a, c) = b.extent();
                for i in 0..3 {
                    lo[i] = lo[i].min(a[i]);
                    hi[i] = hi[i].max(c[i]);
                }
            }
            assert_eq!((lo, hi), ([0.0, 0.0, 0.0], [16.0, 8.0, 16.0]), "f={f}");
            // top face(s) use the grass material (top layer wins)
            let top: Vec<u32> = out.iter().filter(|(_, b)| b.normals.iter().any(|n| n[1] > 0.5)).map(|(k, _)| *k).collect();
            assert_eq!(top, vec![2], "f={f}");
            assert!(quads(&out) <= 6 + 4, "f={f}: {}", quads(&out));
        }
    }

    #[test]
    fn thin_features_vanish_and_clip_is_respected() {
        let baked = vec![air(), cube(true, 1)];
        let m = mats();
        let lm: Vec<Option<LodMats>> = baked.iter().map(lod_mats).collect();
        let mut t = Tile::new(0, 0, 1, 1, 0, 16);
        // one single block: 1/8 of a 2-cell -> dropped
        let i = t.idx(3, 3, 3);
        t.blocks[i] = 1;
        t.mark_all_visible();
        assert_eq!(
            quads(&mesh_chunk_lod(&t, &baked, &LodCtx::new(&t, &baked, &m, &lm, &(0..baked.len()).map(|i| i.to_string()).collect::<Vec<_>>()), 0, 0, 2, None, false, false, None)),
            0
        );
        // solid 16^3 chunk clipped to x 0..4 (not aligned to f = 8): geometry clamped to the clip
        for y in 0..16 {
            for z in 0..16 {
                for x in 0..16 {
                    let i = t.idx(x, y, z);
                    t.blocks[i] = 1;
                }
            }
        }
        let clip = Clip { x1: 0, z1: 0, x2: 4, z2: 15 };
        let out =
            mesh_chunk_lod(&t, &baked, &LodCtx::new(&t, &baked, &m, &lm, &(0..baked.len()).map(|i| i.to_string()).collect::<Vec<_>>()), 0, 0, 8, Some(clip), false, true, None);
        let (lo, hi) = out[&1].extent();
        assert_eq!((lo[0], hi[0], lo[2], hi[2]), (0.0, 5.0, 0.0, 16.0));
    }

    /// A lone 1x1 trunk (8 high) is lost by the coarse mesh at f = 4 and reported as dropped cells
    /// (the splat LODs turn it into Gaussians); a full 4x4x4 block of stone is not dropped.
    #[test]
    fn thin_trunk_cells_are_reported_as_dropped() {
        let baked = vec![air(), cube(true, 1)];
        let m = mats();
        let lm: Vec<Option<LodMats>> = baked.iter().map(lod_mats).collect();
        let mut t = Tile::new(0, 0, 1, 1, 0, 16);
        for y in 0..8 {
            let i = t.idx(5, y, 5);
            t.blocks[i] = 1;
        }
        for y in 0..4 {
            for z in 8..12 {
                for x in 8..12 {
                    let i = t.idx(x, y, z);
                    t.blocks[i] = 1;
                }
            }
        }
        t.mark_all_visible();
        let keys: Vec<String> = (0..baked.len()).map(|i| i.to_string()).collect();
        let (out, _, dropped) = mesh_chunk_lod_dropped(&t, &baked, &LodCtx::new(&t, &baked, &m, &lm, &keys), 0, 0, 4, None, false, false, None, false);
        let mut d = dropped.clone();
        d.sort();
        assert_eq!(d, vec![[4, 0, 4], [4, 4, 4]], "the trunk's two cells");
        assert!(out.values().map(|m| m.quads).sum::<usize>() > 0, "the stone cube stays mesh");
    }

    /// A one-block-thick wall (16 wide, 16 high) survives at every LOD level.
    #[test]
    fn thin_wall_is_kept() {
        let baked = vec![air(), cube(true, 1)];
        let m = mats();
        let lm: Vec<Option<LodMats>> = baked.iter().map(lod_mats).collect();
        let mut t = Tile::new(0, 0, 1, 1, 0, 32);
        for y in 0..16 {
            for x in 0..16 {
                let i = t.idx(x, y, 5);
                t.blocks[i] = 1;
            }
        }
        t.mark_all_visible();
        let keys: Vec<String> = (0..baked.len()).map(|i| i.to_string()).collect();
        for f in FACTORS {
            let out = mesh_chunk_lod(&t, &baked, &LodCtx::new(&t, &baked, &m, &lm, &keys), 0, 0, f, None, false, false, None);
            assert!(quads(&out) > 0, "wall vanished at f={f}");
            let (lo, hi) = out[&1].extent();
            assert_eq!((lo[0], hi[0], lo[1], hi[1]), (0.0, 16.0, 0.0, 16.0), "f={f}");
        }
    }

    /// A lake (water from y 0..5 over a 1-block floor): LOD water surface at the real level.
    #[test]
    fn water_keeps_its_level() {
        let mut water = air();
        water.fluid = Fluid::Water;
        water.fluid_mat = 2;
        let baked = vec![air(), cube(true, 1), water];
        let m = mats();
        let lm: Vec<Option<LodMats>> = baked.iter().map(lod_mats).collect();
        let mut t = Tile::new(0, 0, 1, 1, 0, 32);
        for z in 0..16 {
            for x in 0..16 {
                let i = t.idx(x, 0, z);
                t.blocks[i] = 1;
                for y in 1..6 {
                    let i = t.idx(x, y, z);
                    t.blocks[i] = 2;
                }
            }
        }
        t.mark_all_visible();
        let keys: Vec<String> = (0..baked.len()).map(|i| i.to_string()).collect();
        for f in FACTORS {
            let out = mesh_chunk_lod(&t, &baked, &LodCtx::new(&t, &baked, &m, &lm, &keys), 0, 0, f, None, false, false, None);
            let w = &out[&2];
            let top = w.points.iter().map(|p| p[1]).fold(f32::MIN, f32::max);
            assert!((top - (5.0 + crate::mesh::FLUID_TOP)).abs() < 1e-4, "f={f}: water top {top}");
        }
    }
}
