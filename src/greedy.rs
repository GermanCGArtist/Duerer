//! Greedy meshing: merge adjacent, coplanar, axis-aligned full-cell faces that share a
//! material and UV orientation into rectangles. Textures tile across the rectangle through
//! UVs beyond 0..1 (materials use wrapS/wrapT = repeat), so every block keeps exactly the
//! texel mapping it had as an individual face.
//!
//! A face is mergeable when (in block-local coordinates):
//!   * its normal is axis-aligned and all 4 corners lie on one plane `k = off`,
//!   * its corners are exactly the 4 corners of the unit square in the other two axes,
//!   * its UV map is affine with integer origin and a unit integer basis (|det| = 1),
//!     i.e. one whole texture per cell, possibly rotated or mirrored.
//!
//! Merging never crosses chunk borders (each chunk layer stays independent).
//!
//! T-junctions: merged rectangles meet smaller faces at vertices that are not shared. All
//! coordinates are small integers (exact in f32) or fixed fractions, so the edges are exact
//! and path tracers' watertight intersection shows no cracks.

use crate::mesh::MeshBuf;
use rustc_hash::FxHashMap;
use std::collections::BTreeMap;

const QF: f32 = 4096.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MergeInfo {
    /// Normal axis: 0 = x, 1 = y, 2 = z.
    pub axis: u8,
    pub positive: bool,
    /// Plane offset inside the block along `axis`, quantised by 1/4096.
    pub off_q: i32,
    /// 2 bits per corner (in original corner order): a | b << 1, a/b ∈ {0,1}.
    pub pattern: u8,
    /// UV at (a,b) = (0,0), dUV/da, dUV/db — all small integers.
    pub sig: [i8; 6],
}

pub fn others(k: usize) -> (usize, usize) {
    match k {
        0 => (1, 2),
        1 => (0, 2),
        _ => (0, 1),
    }
}

/// Merge key of a block-local quad, or None if it cannot be merged.
pub fn merge_info(pos: &[[f32; 3]; 4], uv: &[[f32; 2]; 4], normal: [f32; 3]) -> Option<MergeInfo> {
    let k = (0..3).max_by(|&a, &b| normal[a].abs().total_cmp(&normal[b].abs()))?;
    if normal[k].abs() < 0.999 {
        return None;
    }
    let (i, j) = others(k);
    let off = pos[0][k];
    if pos.iter().any(|p| (p[k] - off).abs() > 1e-5) || !(-1e-5..=1.0 + 1e-5).contains(&off) {
        return None;
    }
    let unit = |v: f32| -> Option<u8> {
        if v.abs() < 1e-5 {
            Some(0)
        } else if (v - 1.0).abs() < 1e-5 {
            Some(1)
        } else {
            None
        }
    };
    let mut pattern = 0u8;
    let mut seen = 0u8;
    let mut corner = [0usize; 4];
    for (c, p) in pos.iter().enumerate() {
        let code = unit(p[i])? | (unit(p[j])? << 1);
        if seen & (1 << code) != 0 {
            return None;
        }
        seen |= 1 << code;
        corner[code as usize] = c;
        pattern |= code << (2 * c);
    }
    let (s00, s10, s01, s11) = (uv[corner[0]], uv[corner[1]], uv[corner[2]], uv[corner[3]]);
    let du = [s10[0] - s00[0], s10[1] - s00[1]];
    let dv = [s01[0] - s00[0], s01[1] - s00[1]];
    if (s11[0] - (s00[0] + du[0] + dv[0])).abs() > 1e-4 || (s11[1] - (s00[1] + du[1] + dv[1])).abs() > 1e-4 {
        return None; // not affine (cannot happen for rectangles, but be safe)
    }
    let int = |v: f32| -> Option<i8> {
        let r = v.round();
        ((v - r).abs() < 1e-4 && r.abs() <= 2.0).then_some(r as i8)
    };
    let sig = [int(s00[0])?, int(s00[1])?, int(du[0])?, int(du[1])?, int(dv[0])?, int(dv[1])?];
    let det = sig[2] as i32 * sig[5] as i32 - sig[3] as i32 * sig[4] as i32;
    if det.abs() != 1 {
        return None;
    }
    Some(MergeInfo { axis: k as u8, positive: normal[k] > 0.0, off_q: (off * QF).round() as i32, pattern, sig })
}

/// Collects mergeable faces of one chunk and emits merged rectangles.
#[derive(Default)]
pub struct Greedy {
    buckets: FxHashMap<(u32, MergeInfo, i32), Vec<(i32, i32)>>,
    pub faces_in: usize,
}

impl Greedy {
    /// `cell` is the block position in chunk-local coordinates (x, world y, z).
    pub fn push(&mut self, mat: u32, mi: MergeInfo, cell: [i32; 3]) {
        let k = mi.axis as usize;
        let (i, j) = others(k);
        self.buckets.entry((mat, mi, cell[k])).or_default().push((cell[i], cell[j]));
        self.faces_in += 1;
    }

    /// Emit merged quads into `out`. Returns the number of quads emitted.
    pub fn flush(self, out: &mut BTreeMap<u32, MeshBuf>) -> usize {
        let mut emitted = 0;
        // Fast hash map while collecting; sorted here so the output stays deterministic.
        let mut buckets: Vec<_> = self.buckets.into_iter().collect();
        buckets.sort_unstable_by_key(|a| a.0);
        for ((mat, mi, ck), cells) in buckets {
            let (a0, a1) = (cells.iter().map(|c| c.0).min().unwrap(), cells.iter().map(|c| c.0).max().unwrap());
            let (b0, b1) = (cells.iter().map(|c| c.1).min().unwrap(), cells.iter().map(|c| c.1).max().unwrap());
            let w = (a1 - a0 + 1) as usize;
            let h = (b1 - b0 + 1) as usize;
            let mut grid = vec![false; w * h];
            for &(a, b) in &cells {
                grid[(b - b0) as usize * w + (a - a0) as usize] = true;
            }
            let buf = out.entry(mat).or_default();
            for by in 0..h {
                let mut ax = 0;
                while ax < w {
                    if !grid[by * w + ax] {
                        ax += 1;
                        continue;
                    }
                    let mut rw = 1;
                    while ax + rw < w && grid[by * w + ax + rw] {
                        rw += 1;
                    }
                    let mut rh = 1;
                    'grow: while by + rh < h {
                        for x in ax..ax + rw {
                            if !grid[(by + rh) * w + x] {
                                break 'grow;
                            }
                        }
                        rh += 1;
                    }
                    for y in by..by + rh {
                        for x in ax..ax + rw {
                            grid[y * w + x] = false;
                        }
                    }
                    emit(buf, &mi, ck, a0 + ax as i32, b0 + by as i32, rw as i32, rh as i32);
                    emitted += 1;
                    ax += rw;
                }
            }
        }
        emitted
    }
}

fn emit(buf: &mut MeshBuf, mi: &MergeInfo, ck: i32, a: i32, b: i32, w: i32, h: i32) {
    let k = mi.axis as usize;
    let (i, j) = others(k);
    let s = mi.sig.map(|v| v as f32);
    let mut pos = [[0f32; 3]; 4];
    let mut st = [[0f32; 2]; 4];
    for c in 0..4 {
        let code = (mi.pattern >> (2 * c)) & 3;
        let (ca, cb) = ((code & 1) as i32, (code >> 1) as i32);
        let (da, db) = ((ca * w) as f32, (cb * h) as f32);
        pos[c][k] = ck as f32 + mi.off_q as f32 / QF;
        pos[c][i] = a as f32 + da;
        pos[c][j] = b as f32 + db;
        st[c] = [s[0] + da * s[2] + db * s[4], s[1] + da * s[3] + db * s[5]];
    }
    let mut n = [0f32; 3];
    n[k] = if mi.positive { 1.0 } else { -1.0 };
    buf.add(pos, st, n);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Dir, face_corners};

    /// A full-cube face with MC default UVs and a UV rotation, like model.rs bakes it.
    fn face(d: Dir, rot: i32) -> ([[f32; 3]; 4], [[f32; 2]; 4]) {
        let c = face_corners(d, [0.0; 3], [16.0; 3]);
        let uvl = [[0.0, 0.0], [0.0, 16.0], [16.0, 16.0], [16.0, 0.0]];
        let shift = (rot.rem_euclid(360) / 90) as usize;
        let mut pos = [[0f32; 3]; 4];
        let mut st = [[0f32; 2]; 4];
        for i in 0..4 {
            pos[i] = c[i].map(|v| v / 16.0);
            let u = uvl[(i + shift) % 4];
            st[i] = [u[0] / 16.0, 1.0 - u[1] / 16.0];
        }
        (pos, st)
    }

    /// Affine UV map of a quad: st(p) for a point p on the quad's plane.
    fn uv_at(pos: &[[f32; 3]; 4], st: &[[f32; 2]; 4], i: usize, j: usize, pa: f32, pb: f32) -> [f32; 2] {
        // Solve with corners 0,1,3 (TL, BL, TR) as an affine frame.
        let (o, e1, e2) = (pos[0], pos[1], pos[3]);
        let m = [[e1[i] - o[i], e2[i] - o[i]], [e1[j] - o[j], e2[j] - o[j]]];
        let det = m[0][0] * m[1][1] - m[0][1] * m[1][0];
        let (x, y) = (pa - o[i], pb - o[j]);
        let s = (x * m[1][1] - y * m[0][1]) / det;
        let t = (y * m[0][0] - x * m[1][0]) / det;
        [st[0][0] + s * (st[1][0] - st[0][0]) + t * (st[3][0] - st[0][0]), st[0][1] + s * (st[1][1] - st[0][1]) + t * (st[3][1] - st[0][1])]
    }

    #[test]
    fn merged_rectangle_preserves_texel_mapping() {
        for d in Dir::ALL {
            for rot in [0, 90, 180, 270] {
                let (pos, st) = face(d, rot);
                let n = d.vec();
                let mi = merge_info(&pos, &st, n).unwrap_or_else(|| panic!("{d:?} rot {rot} not mergeable"));
                let k = mi.axis as usize;
                let (i, j) = others(k);
                // 3 x 2 cells at a = 4..7, b = 10..12
                let mut g = Greedy::default();
                for a in 4..7 {
                    for b in 10..12 {
                        let mut cell = [0i32; 3];
                        cell[i] = a;
                        cell[j] = b;
                        cell[k] = 5;
                        g.push(1, mi, cell);
                    }
                }
                let mut out = BTreeMap::new();
                assert_eq!(g.flush(&mut out), 1, "{d:?} rot {rot}");
                let m = &out[&1];
                let mp: [[f32; 3]; 4] = std::array::from_fn(|c| m.points[m.fvi[c] as usize]);
                let ms: [[f32; 2]; 4] = std::array::from_fn(|c| m.st[m.sti[c] as usize]);
                // Normal direction preserved (winding).
                let e1 = [mp[1][0] - mp[0][0], mp[1][1] - mp[0][1], mp[1][2] - mp[0][2]];
                let e2 = [mp[3][0] - mp[0][0], mp[3][1] - mp[0][1], mp[3][2] - mp[0][2]];
                let cr = [e1[1] * e2[2] - e1[2] * e2[1], e1[2] * e2[0] - e1[0] * e2[2], e1[0] * e2[1] - e1[1] * e2[0]];
                assert!(cr[k] * n[k] > 0.0, "{d:?} rot {rot}: winding flipped");
                // Every cell sees the same texels as its own unmerged face (mod 1).
                for a in 4..7 {
                    for b in 10..12 {
                        for (fa, fb) in [(0.25f32, 0.25f32), (0.75, 0.25), (0.5, 0.9)] {
                            let got = uv_at(&mp, &ms, i, j, a as f32 + fa, b as f32 + fb);
                            let want = uv_at(&pos, &st, i, j, fa, fb);
                            for c in 0..2 {
                                let dlt = (got[c] - want[c]).rem_euclid(1.0);
                                assert!(dlt < 1e-4 || dlt > 1.0 - 1e-4, "{d:?} rot {rot} cell {a},{b}: {got:?} vs {want:?}");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn l_shape_and_materials() {
        let (pos, st) = face(Dir::Up, 0);
        let mi = merge_info(&pos, &st, Dir::Up.vec()).unwrap();
        let mut g = Greedy::default();
        // L shape: (0,0),(1,0),(0,1) of material 1, (1,1) of material 2
        for (x, z) in [(0, 0), (1, 0), (0, 1)] {
            g.push(1, mi, [x, 64, z]);
        }
        g.push(2, mi, [1, 64, 1]);
        let mut out = BTreeMap::new();
        assert_eq!(g.flush(&mut out), 3); // L -> 2 rects, other material -> 1
        let area = |m: &MeshBuf| -> f32 {
            (0..m.quads)
                .map(|q| {
                    let p: Vec<[f32; 3]> = (0..4).map(|c| m.points[m.fvi[q * 4 + c] as usize]).collect();
                    ((p[2][0] - p[0][0]) * (p[2][2] - p[0][2])).abs()
                })
                .sum()
        };
        assert_eq!(area(&out[&1]), 3.0);
        assert_eq!(area(&out[&2]), 1.0);
    }

    #[test]
    fn partial_and_tilted_faces_are_not_merged() {
        // half-height side (slab side / water side)
        let c = face_corners(Dir::North, [0.0; 3], [16.0, 8.0, 16.0]).map(|p| p.map(|v| v / 16.0));
        let st = [[0.0, 1.0], [0.0, 0.5], [1.0, 0.5], [1.0, 1.0]];
        assert!(merge_info(&c, &st, Dir::North.vec()).is_none());
        // sub-rect UVs (e.g. a 4x4 pixel patch)
        let (pos, _) = face(Dir::Up, 0);
        let st = [[0.0, 1.0], [0.0, 0.75], [0.25, 0.75], [0.25, 1.0]];
        assert!(merge_info(&pos, &st, Dir::Up.vec()).is_none());
        // tilted normal (cross plant)
        let (pos, st) = face(Dir::Up, 0);
        assert!(merge_info(&pos, &st, [std::f32::consts::FRAC_1_SQRT_2, std::f32::consts::FRAC_1_SQRT_2, 0.0]).is_none());
        // inset plane (e.g. water top at 14/16) is fine
        let mut p2 = pos;
        for p in &mut p2 {
            p[1] = 0.875;
        }
        let (_, st) = face(Dir::Up, 0);
        assert_eq!(merge_info(&p2, &st, Dir::Up.vec()).unwrap().off_q, 3584);
    }
}
