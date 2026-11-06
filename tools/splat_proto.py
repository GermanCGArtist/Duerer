"""Prototype: hybrid LOD = coarse bulk mesh + Gaussian splats for detail geometry.

usage: python splat_proto.py <export stage dir> <level 0..3> <out.usdc> [--mode mesh|hybrid|full]

  full    full-detail meshes only (reference)
  mesh    the existing LOD level `level` (coarse re-voxelised meshes, as today)
  hybrid  LOD level `level` without detail materials + splats generated from the full-detail
          detail quads, merged per (cell of 2^level blocks, facing direction)

Detail = materials with alpha (cutout: leaves, plants, flowers, bars, panes; translucent: glass).
Each detail quad is a rectangle with area A, centre c, edge vectors u, v; its second moment is
c c^T + (u u^T + v v^T) / 12. Quads are accumulated per bucket (area-weighted); the bucket's mean
and covariance give one Gaussian (rotation + scales from the eigen decomposition, thickness clamped).
Colour = area- and coverage-weighted average texel colour (tint is baked into the textures),
lit with the same sun as the meshes (splats carry radiance, they are not shaded by the renderer).
Opacity matches the integrated coverage: o = sum(A * coverage) / (2 pi s1 s2), clamped.
"""

import argparse
import math
import os
import re
import sys

import numpy as np
from PIL import Image
from pxr import Gf, Sdf, Usd, UsdGeom, UsdShade, UsdVol, Vt

SH0 = 0.28209479177387814
SUN = np.array([-0.40, 0.77, 0.50])  # Y-up direction towards the sun (matches the Blender render sun)
SUN = SUN / np.linalg.norm(SUN)
AMBIENT, DIFFUSE = 0.45, 0.65


def material_info(stage):
    """name -> (kind, mean linear-ish rgb, coverage) for every material."""
    info = {}
    root = os.path.dirname(stage.GetRootLayer().realPath)
    for m in stage.GetPrimAtPath("/World/Materials").GetChildren():
        if m.GetTypeName() != "Material":
            continue
        ps = m.GetChild("PreviewSurface")
        tex = m.GetChild("Texture")
        kind = "opaque"
        if ps:
            if ps.GetAttribute("inputs:opacityThreshold").HasAuthoredValue():
                kind = "cutout"
            elif ps.GetAttribute("inputs:opacity").HasAuthoredConnections():
                kind = "translucent"
            elif ps.GetAttribute("inputs:opacity").HasAuthoredValue() and ps.GetAttribute("inputs:opacity").Get() < 1:
                kind = "water"
        rgb, cov = np.array([0.5, 0.5, 0.5]), 1.0
        if tex:
            f = tex.GetAttribute("inputs:file").Get()
            path = f.resolvedPath or os.path.join(root, f.path)
            try:
                im = np.asarray(Image.open(path).convert("RGBA"), dtype=np.float32) / 255.0
                a = im[..., 3]
                if kind == "cutout":
                    w = (a > 0.5).astype(np.float32)
                    cov = float(w.mean())
                else:
                    w = a
                    cov = float(a.mean())
                if w.sum() > 0:
                    rgb = (im[..., :3] * w[..., None]).sum((0, 1)) / w.sum()
            except Exception as e:  # missing texture: keep grey
                print("texture", path, e, file=sys.stderr)
        elif ps and ps.GetAttribute("inputs:diffuseColor").HasAuthoredValue():
            rgb = np.array(ps.GetAttribute("inputs:diffuseColor").Get())
        info[m.GetName()] = (kind, rgb, cov)
    return info


def is_detail(name, info):
    kind = info.get(name, ("opaque",))[0]
    return kind in ("cutout", "translucent")


def mesh_quads(mesh, offset):
    pts = np.array(mesh.GetPointsAttr().Get(), dtype=np.float64) + offset
    fvi = np.array(mesh.GetFaceVertexIndicesAttr().Get()).reshape(-1, 4)
    return pts[fvi]  # (n, 4, 3)


def splats_from_quads(quads, rgb, cov, cell):
    """quads: list of (n,4,3) arrays with per-array (rgb, coverage). Returns gaussian arrays."""
    keys, A_l, M1, M2, C, AC, Nrm = [], [], [], [], [], [], []
    for q, col, cv in zip(quads, rgb, cov):
        p0, p1, p3 = q[:, 0], q[:, 1], q[:, 3]
        u, v = p1 - p0, p3 - p0
        n = np.cross(u, v)
        A = np.linalg.norm(n, axis=1)
        ok = A > 1e-9
        u, v, n, A, q = u[ok], v[ok], n[ok] / A[ok, None], A[ok], q[ok]
        c = q.mean(axis=1)
        # bucket: cell + dominant facing direction (keeps front/back and orientation separate)
        ax = np.abs(n).argmax(1)
        sg = np.sign(n[np.arange(len(n)), ax]).astype(int)
        cellk = np.floor(c / cell).astype(int)
        for i in range(len(A)):
            keys.append((cellk[i, 0], cellk[i, 1], cellk[i, 2], ax[i], sg[i]))
        A_l.append(A)
        M1.append(c * A[:, None])
        second = np.einsum("ni,nj->nij", c, c) + (np.einsum("ni,nj->nij", u, u) + np.einsum("ni,nj->nij", v, v)) / 12.0
        M2.append(second * A[:, None, None])
        C.append(np.repeat(col[None] * cv, len(A), 0) * A[:, None])
        AC.append(A * cv)
        Nrm.append(n * A[:, None])
    if not keys:
        return None
    A = np.concatenate(A_l); M1 = np.concatenate(M1); M2 = np.concatenate(M2)
    C = np.concatenate(C); AC = np.concatenate(AC); Nrm = np.concatenate(Nrm)
    uniq = {}
    idx = np.array([uniq.setdefault(k, len(uniq)) for k in keys])
    G = len(uniq)
    sA = np.bincount(idx, A, G)
    sAC = np.bincount(idx, AC, G)
    m1 = np.stack([np.bincount(idx, M1[:, i], G) for i in range(3)], 1)
    m2 = np.stack([np.stack([np.bincount(idx, M2[:, i, j], G) for j in range(3)], 1) for i in range(3)], 1)
    col = np.stack([np.bincount(idx, C[:, i], G) for i in range(3)], 1) / np.maximum(sAC, 1e-9)[:, None]
    nrm = np.stack([np.bincount(idx, Nrm[:, i], G) for i in range(3)], 1)
    nrm /= np.maximum(np.linalg.norm(nrm, axis=1), 1e-9)[:, None]
    mean = m1 / sA[:, None]
    covm = m2 / sA[:, None, None] - np.einsum("ni,nj->nij", mean, mean)
    w, V = np.linalg.eigh(covm)  # ascending eigenvalues
    w = np.maximum(w, 0)
    s = np.sqrt(w)
    s[:, 0] = np.maximum(s[:, 0], 0.03 * cell)  # thickness (smallest axis)
    s[:, 1:] = np.maximum(s[:, 1:], 0.08)
    # opacity: integrated coverage of the bucket over the Gaussian's footprint
    op = np.clip(sAC / (2 * math.pi * s[:, 1] * s[:, 2]), 0.02, 0.99)
    # baked sun lighting (two-sided: foliage and glass are seen from both sides)
    lit = AMBIENT + DIFFUSE * np.abs(nrm @ SUN)
    col = np.clip(col * lit[:, None], 0, 1)
    # rotation matrices with det +1 -> quaternions (columns = local x, y, z axes: largest, middle, thin)
    R = np.stack([V[:, :, 2], V[:, :, 1], V[:, :, 0]], 2)
    det = np.linalg.det(R)
    R[det < 0, :, 2] *= -1
    scales = np.stack([s[:, 2], s[:, 1], s[:, 0]], 1)
    quats = [Gf.Matrix3d(*R[i].T.flatten().tolist()).ExtractRotation().GetQuat() for i in range(G)]
    return mean, quats, scales, op, col


def write_splats(stage, path, g):
    mean, quats, scales, op, col = g
    p = UsdVol.ParticleField3DGaussianSplat.Define(stage, path)
    prim = p.GetPrim()
    UsdVol.ParticleFieldPositionAttributeAPI(prim).CreatePositionsAttr(Vt.Vec3fArray.FromNumpy(mean.astype(np.float32)))
    UsdVol.ParticleFieldOrientationAttributeAPI(prim).CreateOrientationsAttr(Vt.QuatfArray([Gf.Quatf(q) for q in quats]))
    UsdVol.ParticleFieldScaleAttributeAPI(prim).CreateScalesAttr(Vt.Vec3fArray.FromNumpy(scales.astype(np.float32)))
    UsdVol.ParticleFieldOpacityAttributeAPI(prim).CreateOpacitiesAttr(Vt.FloatArray.FromNumpy(op.astype(np.float32)))
    sh = UsdVol.ParticleFieldSphericalHarmonicsAttributeAPI(prim)
    sh.CreateRadianceSphericalHarmonicsDegreeAttr(0)
    sh.CreateRadianceSphericalHarmonicsCoefficientsAttr(Vt.Vec3fArray.FromNumpy(((col - 0.5) / SH0).astype(np.float32)))
    lo = (mean - 3 * scales.max(1)[:, None]).min(0)
    hi = (mean + 3 * scales.max(1)[:, None]).max(0)
    p.CreateExtentAttr(Vt.Vec3fArray([Gf.Vec3f(*lo.tolist()), Gf.Vec3f(*hi.tolist())]))
    return len(mean)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("stage_dir")
    ap.add_argument("level", type=int)
    ap.add_argument("out")
    ap.add_argument("--mode", default="hybrid", choices=["hybrid", "mesh", "full"])
    a = ap.parse_args()
    names = ["full", "lod1", "lod2", "lod3"]
    stage = Usd.Stage.Open(os.path.join(a.stage_dir, "world.usda"))  # loads all tiles
    info = material_info(stage)
    L = stage.GetSessionLayer()
    level = 0 if a.mode == "full" else a.level
    cell = float(2 ** a.level)
    n_splats = n_quads_mesh = n_quads_detail = 0
    with Usd.EditContext(stage, L):
        for lod in [p for p in stage.Traverse() if p.GetName() == "Lod"]:
            chunk = lod.GetParent()
            off = np.array(UsdGeom.Xformable(chunk).ComputeLocalToWorldTransform(Usd.TimeCode.Default()).ExtractTranslation())
            items = {c.GetName(): c for c in lod.GetChildren()}
            for nm, it in items.items():
                UsdGeom.Imageable(it).GetVisibilityAttr().Set("inherited" if nm == names[level] else "invisible")
            if a.mode != "hybrid":
                for m in items[names[level]].GetChildren():
                    n_quads_mesh += len(m.GetAttribute("faceVertexCounts").Get() or [])
                continue
            # bulk: level item without detail materials
            for m in items[names[level]].GetChildren():
                if is_detail(m.GetName(), info):
                    UsdGeom.Imageable(m).GetVisibilityAttr().Set("invisible")
                else:
                    n_quads_mesh += len(m.GetAttribute("faceVertexCounts").Get() or [])
            # detail splats from the full-detail quads
            quads, cols, covs = [], [], []
            for m in items["full"].GetChildren():
                if is_detail(m.GetName(), info):
                    q = mesh_quads(UsdGeom.Mesh(m), np.zeros(3))  # chunk-local (chunk origins are multiples of 16)
                    quads.append(q)
                    cols.append(info[m.GetName()][1])
                    covs.append(info[m.GetName()][2])
                    n_quads_detail += len(q)
            g = splats_from_quads(quads, cols, covs, cell)
            if g is not None:
                # splats live in the LOD item they belong to: same transform, switched with the level
                n_splats += write_splats(stage, items[names[level]].GetPath().AppendChild("DetailSplats").pathString, g)
    flat = stage.Flatten()
    flat.Export(a.out)
    print("mode %s level %d (cell %g): mesh quads %d, detail quads %d -> splats %d" % (a.mode, level, cell, n_quads_mesh, n_quads_detail, n_splats))


if __name__ == "__main__":
    main()
