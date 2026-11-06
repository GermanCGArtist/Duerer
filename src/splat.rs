//! Hybrid LOD detail: Gaussian splats for geometry that coarse re-voxelisation destroys.
//!
//! "Detail" block states (`is_detail`): leaves, plants, flowers, glass, panes, bars, fences, walls,
//! torches, lanterns, … – everything non-fluid that is thin, not structural (no full side) or uses a
//! cutout / translucent material. With `--lod-splats` the coarse levels re-voxelise only the bulk
//! (detail states count as air there), and each coarse LOD item gets a `DetailSplats` prim
//! (`ParticleField3DGaussianSplat`) built from the *full-detail* quads of the detail blocks:
//!
//! * every visible detail quad is a rectangle (area A, centre c, edges u, v, normal n);
//! * quads are grouped per cell of the level (2/4/8 blocks); at 2-block cells also per facing
//!   direction (keeps front/back faces of thin walls apart), coarser levels merge all directions;
//! * one Gaussian per group by area-weighted moment matching: mean = Σ A c / Σ A,
//!   covariance = Σ A (c cᵀ + (u uᵀ + v vᵀ) / 12) / Σ A − mean meanᵀ; its eigen decomposition gives the
//!   rotation and the scales (standard deviations; the thin axis is clamped);
//! * colour = coverage-weighted average texel colour of the materials (biome tint is baked into the
//!   textures), with the sun baked in: splats carry radiance and are not shaded by renderers;
//! * opacity = Σ A·coverage / (2π s₁ s₂), i.e. the Gaussian's integrated alpha matches the covered
//!   area, clamped to [0.02, 0.99]; the two largest axes are enlarged first (1.5× flat, 1.2× volumetric,
//!   v0.4.2) so neighbouring splats overlap instead of leaving holes.
//! * v0.4.2: solid blocks in cells the coarse mesh drops (thin trunks, poles, single blocks) are
//!   splatted too (`lod::mesh_chunk_lod_dropped`, `mesh::SolidQuads`).

use crate::model::{Baked, Fluid};
use crate::textures::{MatKind, Material, Materials};
use std::collections::HashMap;

/// One visible full-detail quad of a detail block (chunk-local position, resolved material).
#[derive(Clone, Copy, Debug)]
pub struct DetailQuad {
    pub pos: [[f32; 3]; 4],
    pub mat: u32,
}

/// Gaussians of one LOD item, chunk-local.
#[derive(Clone, Debug, Default)]
pub struct Splats {
    pub pos: Vec<[f32; 3]>,
    /// rotation quaternions (w, x, y, z): local x/y/z axes = largest / middle / thinnest extent
    pub rot: Vec<[f32; 4]>,
    /// standard deviations along the local axes
    pub scale: Vec<[f32; 3]>,
    pub opacity: Vec<f32>,
    /// display colour 0..1 (sun baked in)
    pub color: Vec<[f32; 3]>,
}

impl Splats {
    pub fn len(&self) -> usize {
        self.pos.len()
    }
    pub fn is_empty(&self) -> bool {
        self.pos.is_empty()
    }
}

/// Enlargement of flat / volumetric splats against their moment-matched extent (v0.4.2).
pub const GROW_FLAT: f64 = 1.5;
pub const GROW_VOLUME: f64 = 1.2;

/// Ambient + diffuse weights of the baked sun light.
const AMBIENT: f32 = 0.45;
const DIFFUSE: f32 = 0.65;

/// Direction towards the sun of `lights.usda` (DistantLight, rotateXYZ (-50, 35, 0): the light shines
/// along its local -Z), Y-up world.
pub fn sun_dir() -> [f32; 3] {
    let (ax, ay) = ((-50f32).to_radians(), 35f32.to_radians());
    // rotateXYZ = rotate about X, then Y, then Z (column vectors: Rz * Ry * Rx * v)
    let v = [0.0f32, 0.0, -1.0];
    let rx = [v[0], v[1] * ax.cos() - v[2] * ax.sin(), v[1] * ax.sin() + v[2] * ax.cos()];
    let ry = [rx[0] * ay.cos() + rx[2] * ay.sin(), rx[1], -rx[0] * ay.sin() + rx[2] * ay.cos()];
    [-ry[0], -ry[1], -ry[2]]
}

/// Block states rendered as splats in the coarse LOD levels.
pub fn is_detail(b: &Baked, mats: &Materials) -> bool {
    if b.quads.is_empty() || b.fluid != Fluid::None {
        return false;
    }
    let structural = b.full_geom.iter().any(|&g| g);
    let see_through = b.quads.iter().any(|q| matches!(mats.kind(q.mat), MatKind::Cutout | MatKind::Translucent));
    !structural || see_through
}

/// Symmetric 3x3 eigen decomposition (cyclic Jacobi). Returns eigenvalues and eigenvectors
/// (columns of `v`), unsorted.
fn eigen_sym(mut a: [[f64; 3]; 3]) -> ([f64; 3], [[f64; 3]; 3]) {
    let mut v = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    for _ in 0..32 {
        let off = a[0][1].abs() + a[0][2].abs() + a[1][2].abs();
        if off < 1e-12 {
            break;
        }
        for (p, q) in [(0usize, 1usize), (0, 2), (1, 2)] {
            if a[p][q].abs() < 1e-15 {
                continue;
            }
            let theta = (a[q][q] - a[p][p]) / (2.0 * a[p][q]);
            let t = theta.signum() / (theta.abs() + (theta * theta + 1.0).sqrt());
            let t = if theta == 0.0 { 1.0 } else { t };
            let c = 1.0 / (t * t + 1.0).sqrt();
            let s = t * c;
            // A' = Jᵀ A J
            for k in 0..3 {
                let (akp, akq) = (a[k][p], a[k][q]);
                a[k][p] = c * akp - s * akq;
                a[k][q] = s * akp + c * akq;
            }
            for k in 0..3 {
                let (apk, aqk) = (a[p][k], a[q][k]);
                a[p][k] = c * apk - s * aqk;
                a[q][k] = s * apk + c * aqk;
            }
            for row in v.iter_mut() {
                let (vkp, vkq) = (row[p], row[q]);
                row[p] = c * vkp - s * vkq;
                row[q] = s * vkp + c * vkq;
            }
        }
    }
    ([a[0][0], a[1][1], a[2][2]], v)
}

/// Quaternion (w, x, y, z) of a rotation matrix given by its columns.
fn quat_from_cols(c: [[f64; 3]; 3]) -> [f32; 4] {
    // m[r][k] = c[k][r]
    let m = |r: usize, k: usize| c[k][r];
    let tr = m(0, 0) + m(1, 1) + m(2, 2);
    let (w, x, y, z) = if tr > 0.0 {
        let s = (tr + 1.0).sqrt() * 2.0;
        (0.25 * s, (m(2, 1) - m(1, 2)) / s, (m(0, 2) - m(2, 0)) / s, (m(1, 0) - m(0, 1)) / s)
    } else if m(0, 0) > m(1, 1) && m(0, 0) > m(2, 2) {
        let s = (1.0 + m(0, 0) - m(1, 1) - m(2, 2)).sqrt() * 2.0;
        ((m(2, 1) - m(1, 2)) / s, 0.25 * s, (m(0, 1) + m(1, 0)) / s, (m(0, 2) + m(2, 0)) / s)
    } else if m(1, 1) > m(2, 2) {
        let s = (1.0 + m(1, 1) - m(0, 0) - m(2, 2)).sqrt() * 2.0;
        ((m(0, 2) - m(2, 0)) / s, (m(0, 1) + m(1, 0)) / s, 0.25 * s, (m(1, 2) + m(2, 1)) / s)
    } else {
        let s = (1.0 + m(2, 2) - m(0, 0) - m(1, 1)).sqrt() * 2.0;
        ((m(1, 0) - m(0, 1)) / s, (m(0, 2) + m(2, 0)) / s, (m(1, 2) + m(2, 1)) / s, 0.25 * s)
    };
    let l = (w * w + x * x + y * y + z * z).sqrt();
    [(w / l) as f32, (x / l) as f32, (y / l) as f32, (z / l) as f32]
}

#[derive(Default, Clone, Copy)]
struct Acc {
    a: f64,
    ac: f64,
    m1: [f64; 3],
    m2: [[f64; 3]; 3],
    col: [f64; 3],
    lit: f64,
}

/// Gaussians for the detail quads of one chunk at cell size `cell` (blocks).
pub fn build(quads: &[DetailQuad], mats: &[Material], cell: f32, sun: [f32; 3]) -> Splats {
    let mut groups: HashMap<[i32; 5], Acc> = HashMap::new();
    let per_dir = cell <= 2.0;
    for q in quads {
        let p: [[f64; 3]; 4] = q.pos.map(|v| v.map(|x| x as f64));
        let u = [p[1][0] - p[0][0], p[1][1] - p[0][1], p[1][2] - p[0][2]];
        let v = [p[3][0] - p[0][0], p[3][1] - p[0][1], p[3][2] - p[0][2]];
        let n = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]];
        let a = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        if a < 1e-9 {
            continue;
        }
        let n = n.map(|x| x / a);
        let c: [f64; 3] = std::array::from_fn(|i| (p[0][i] + p[1][i] + p[2][i] + p[3][i]) / 4.0);
        let (ax, sg) = {
            let m = (0..3).max_by(|&i, &j| n[i].abs().total_cmp(&n[j].abs())).unwrap();
            (m as i32, if n[m] >= 0.0 { 1 } else { -1 })
        };
        let key = [
            (c[0] / cell as f64).floor() as i32,
            (c[1] / cell as f64).floor() as i32,
            (c[2] / cell as f64).floor() as i32,
            if per_dir { ax } else { 0 },
            if per_dir { sg } else { 0 },
        ];
        let m = &mats[q.mat as usize];
        let cov = m.coverage.clamp(0.0, 1.0) as f64;
        let g = groups.entry(key).or_default();
        g.a += a;
        g.ac += a * cov;
        for i in 0..3 {
            g.m1[i] += a * c[i];
            g.col[i] += a * cov * m.color[i] as f64;
            for j in 0..3 {
                g.m2[i][j] += a * (c[i] * c[j] + (u[i] * u[j] + v[i] * v[j]) / 12.0);
            }
        }
        let ndl = (n[0] * sun[0] as f64 + n[1] * sun[1] as f64 + n[2] * sun[2] as f64).abs();
        g.lit += a * ndl;
    }
    // deterministic order
    let mut keys: Vec<[i32; 5]> = groups.keys().copied().collect();
    keys.sort();
    let mut out = Splats::default();
    let min_thick = 0.03 * cell as f64;
    for k in keys {
        let g = groups[&k];
        if g.ac <= 1e-9 {
            continue;
        }
        let mean = g.m1.map(|x| x / g.a);
        let mut cov = [[0f64; 3]; 3];
        for i in 0..3 {
            for j in 0..3 {
                cov[i][j] = g.m2[i][j] / g.a - mean[i] * mean[j];
            }
        }
        let (w, vecs) = eigen_sym(cov);
        // order axes by decreasing extent
        let mut idx = [0usize, 1, 2];
        idx.sort_by(|&i, &j| w[j].total_cmp(&w[i]));
        let col_of = |k: usize| [vecs[0][k], vecs[1][k], vecs[2][k]];
        let (e0, e1) = (col_of(idx[0]), col_of(idx[1]));
        let e2 = [e0[1] * e1[2] - e0[2] * e1[1], e0[2] * e1[0] - e0[0] * e1[2], e0[0] * e1[1] - e0[1] * e1[0]]; // right-handed
        let s0 = w[idx[0]].max(0.0).sqrt().max(0.08);
        let s1 = w[idx[1]].max(0.0).sqrt().max(0.08);
        let s2 = w[idx[2]].max(0.0).sqrt().max(min_thick);
        // A Gaussian with the patch's standard deviation looks smaller than the patch (it fades
        // out), so neighbouring splats leave holes. Enlarge flat splats 1.5x and volumetric ones
        // 1.2x in their two largest axes; the opacity below keeps the integrated coverage.
        let k = if s2 < 0.35 * s1 { GROW_FLAT } else { GROW_VOLUME };
        let (s0, s1) = (s0 * k, s1 * k);
        let opacity = (g.ac / (2.0 * std::f64::consts::PI * s0 * s1)).clamp(0.02, 0.99);
        let lit = AMBIENT as f64 + DIFFUSE as f64 * (g.lit / g.a);
        let color = g.col.map(|x| ((x / g.ac) * lit).clamp(0.0, 1.0) as f32);
        out.pos.push(mean.map(|x| x as f32));
        out.rot.push(quat_from_cols([e0, e1, e2]));
        out.scale.push([s0 as f32, s1 as f32, s2 as f32]);
        out.opacity.push(opacity as f32);
        out.color.push(color);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mat(cov: f32) -> Material {
        Material { name: "leaves".into(), file: None, kind: MatKind::Cutout, color: [0.2, 0.6, 0.1], layers: vec![], force: None, emissive: None, coverage: cov, normal_map: None, orm_map: None }
    }

    fn rotate(q: [f32; 4], v: [f64; 3]) -> [f64; 3] {
        let [w, x, y, z] = q.map(|c| c as f64);
        // v' = q v q*
        let t = [2.0 * (y * v[2] - z * v[1]), 2.0 * (z * v[0] - x * v[2]), 2.0 * (x * v[1] - y * v[0])];
        [v[0] + w * t[0] + (y * t[2] - z * t[1]), v[1] + w * t[1] + (z * t[0] - x * t[2]), v[2] + w * t[2] + (x * t[1] - y * t[0])]
    }

    /// A 2x2 block floor (four unit quads facing up) becomes one flat Gaussian: centred, flat along
    /// y, extent matching a 2x2 square (sd = 2/sqrt(12)), full coverage -> high opacity.
    #[test]
    fn flat_square_becomes_one_flat_gaussian() {
        let mut quads = Vec::new();
        for (x, z) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
            quads.push(DetailQuad { pos: [[x, 1.0, z], [x, 1.0, z + 1.0], [x + 1.0, 1.0, z + 1.0], [x + 1.0, 1.0, z]], mat: 0 });
        }
        let s = build(&quads, &[mat(1.0)], 2.0, [0.0, 1.0, 0.0]);
        assert_eq!(s.len(), 1);
        let p = s.pos[0];
        assert!((p[0] - 1.0).abs() < 1e-5 && (p[1] - 1.0).abs() < 1e-5 && (p[2] - 1.0).abs() < 1e-5);
        let sd = 2.0 / 12f32.sqrt() * GROW_FLAT as f32;
        assert!((s.scale[0][0] - sd).abs() < 1e-4 && (s.scale[0][1] - sd).abs() < 1e-4, "{:?}", s.scale[0]);
        assert!(s.scale[0][2] <= 0.06 + 1e-6);
        // thin local z axis maps to world y
        let n = rotate(s.rot[0], [0.0, 0.0, 1.0]);
        assert!(n[1].abs() > 0.999, "{n:?}");
        // integrated coverage = covered area: o * 2 pi s0 s1 = 4
        let o = s.opacity[0] as f64 * 2.0 * std::f64::consts::PI * (s.scale[0][0] * s.scale[0][1]) as f64;
        assert!((o - 4.0).abs() < 1e-3, "{o}");
        // lit from straight above: colour = albedo * (ambient + diffuse), clamped
        assert!((s.color[0][1] - (0.6f32 * (AMBIENT + DIFFUSE)).min(1.0)).abs() < 1e-5);
    }

    /// Half-covered leaves give about half the opacity of fully covered faces.
    #[test]
    fn coverage_scales_opacity() {
        let q = vec![DetailQuad { pos: [[0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 1.0], [1.0, 0.0, 0.0]], mat: 0 }];
        let full = build(&q, &[mat(1.0)], 2.0, [0.0, 1.0, 0.0]).opacity[0];
        let half = build(&q, &[mat(0.25)], 2.0, [0.0, 1.0, 0.0]).opacity[0];
        assert!(half < full * 0.6, "{half} vs {full}");
    }

    #[test]
    fn eigen_recovers_rotated_axes() {
        // diag(4, 1, 0.01) rotated 30° about y
        let (c, s) = (30f64.to_radians().cos(), 30f64.to_radians().sin());
        let r = [[c, 0.0, s], [0.0, 1.0, 0.0], [-s, 0.0, c]];
        let d = [4.0, 1.0, 0.01];
        let mut a = [[0f64; 3]; 3];
        for i in 0..3 {
            for j in 0..3 {
                a[i][j] = (0..3).map(|k| r[i][k] * d[k] * r[j][k]).sum();
            }
        }
        let (w, _) = eigen_sym(a);
        let mut w = w.to_vec();
        w.sort_by(|a, b| b.total_cmp(a));
        assert!((w[0] - 4.0).abs() < 1e-9 && (w[1] - 1.0).abs() < 1e-9 && (w[2] - 0.01).abs() < 1e-9);
    }

    #[test]
    fn sun_points_up() {
        let s = sun_dir();
        assert!(s[1] > 0.5 && ((s[0] * s[0] + s[1] * s[1] + s[2] * s[2]) - 1.0).abs() < 1e-5);
    }
}
