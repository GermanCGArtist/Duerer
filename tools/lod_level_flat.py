"""Write a flattened stage that shows one LOD level everywhere (for Blender / comparison renders).

usage: python lod_level_flat.py <stage>/world.usda <level 0..3> <out.usdc> [--no-splats]

Loads every tile payload, makes LOD item `level` (0 = full, 1-3 = lod1-lod3) visible in all chunks and
hides the others, optionally hides the DetailSplats (bulk mesh only), and flattens the result into
one layer. Blender imports visible prims only; Blender 5.3 turns DetailSplats
(ParticleField3DGaussianSplat) into Gaussian-splat point clouds (EEVEE and Cycles).
"""
import argparse

from pxr import Usd, UsdGeom

NAMES = ["full", "lod1", "lod2", "lod3"]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("stage")
    ap.add_argument("level", type=int, choices=range(4))
    ap.add_argument("out")
    ap.add_argument("--no-splats", action="store_true")
    a = ap.parse_args()
    st = Usd.Stage.Open(a.stage)
    n_items = n_splats = n_points = 0
    with Usd.EditContext(st, st.GetSessionLayer()):
        for lod in (p for p in st.Traverse() if p.GetName() == "Lod"):
            for item in lod.GetChildren():
                on = item.GetName() == NAMES[a.level]
                UsdGeom.Imageable(item).GetVisibilityAttr().Set("inherited" if on else "invisible")
                n_items += on
                sp = item.GetChild("DetailSplats")
                if on and sp:
                    if a.no_splats:
                        UsdGeom.Imageable(sp).GetVisibilityAttr().Set("invisible")
                    else:
                        n_splats += 1
                        n_points += len(sp.GetAttribute("positions").Get() or [])
    st.Flatten().Export(a.out)
    print("level %s: %d chunks, %d splat prims, %d splats -> %s" % (NAMES[a.level], n_items, n_splats, n_points, a.out))


if __name__ == "__main__":
    main()
