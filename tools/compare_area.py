"""Check that two exports cover the same surface: total area per (material, face normal).

usage: python compare_area.py <a/world.usda> <b/world.usda>

Meant for greedy vs. non-greedy exports of the same area: the topology differs, but every
material must cover exactly the same area in each of the 6 axis directions (and the same
area of non-axis faces such as plants). Exit code 1 on any mismatch.
"""
import sys
from collections import defaultdict

import numpy as np
from pxr import Usd, UsdGeom, UsdShade


def areas(path):
    stage = Usd.Stage.Open(path)
    cache = UsdGeom.XformCache()
    acc = defaultdict(float)
    faces = 0
    for prim in stage.Traverse():
        if not prim.IsA(UsdGeom.Mesh):
            continue
        mesh = UsdGeom.Mesh(prim)
        mat, _ = UsdShade.MaterialBindingAPI(prim).ComputeBoundMaterial()
        name = mat.GetPrim().GetName() if mat else "<none>"
        pts = np.array(mesh.GetPointsAttr().Get(), dtype=np.float64)
        idx = np.array(mesh.GetFaceVertexIndicesAttr().Get(), dtype=np.int64).reshape(-1, 4)
        faces += len(idx)
        p = pts[idx]  # (n, 4, 3)
        # Quads are planar: area = |cross(diagonals)| / 2; the cross also gives the normal.
        c = np.cross(p[:, 2] - p[:, 0], p[:, 3] - p[:, 1])
        a = np.linalg.norm(c, axis=1) / 2
        n = c / np.maximum(np.linalg.norm(c, axis=1, keepdims=True), 1e-12)
        key = np.where(np.abs(n).max(axis=1) > 0.999, np.argmax(np.abs(n), axis=1) * 2 + (n[np.arange(len(n)), np.argmax(np.abs(n), axis=1)] > 0), 6)
        for k in range(7):
            s = a[key == k].sum()
            if s:
                acc[(name, ["-x", "+x", "-y", "+y", "-z", "+z", "tilted"][k])] += s
    return acc, faces


def main():
    (a, fa), (b, fb) = areas(sys.argv[1]), areas(sys.argv[2])
    bad = [(k, a.get(k, 0), b.get(k, 0)) for k in sorted(set(a) | set(b)) if abs(a.get(k, 0) - b.get(k, 0)) > 1e-3 * max(1, a.get(k, 0))]
    print(f"faces: {fa} vs {fb} ({fa / max(fb, 1):.2f}x)")
    print(f"(material, direction) groups: {len(a)} vs {len(b)}, total area {sum(a.values()):.1f} vs {sum(b.values()):.1f}")
    for k, x, y in bad[:20]:
        print(f"  MISMATCH {k}: {x:.3f} vs {y:.3f}")
    print("RESULT:", "SAME AREA" if not bad else f"{len(bad)} MISMATCHES")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
