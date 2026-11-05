"""Camera-based LOD selection for tools without live UsdLod support (usdrecord, Blender, ...).

usage: python lod_select.py <stage/world.usda> <name> --eye x,y,z --target x,y,z [--lens mm]

Evaluates every UsdLod distance heuristic for the eye position (same code as the usdview plugin)
and writes, next to world.usda:
  lod_<name>.usda   visibility overrides for the selected LOD items + a camera /DuererCam_<name>
  view_<name>.usda  root stage: subLayers [lod_<name>.usda, world.usda]
Render e.g. with: usdrecord --camera /DuererCam_<name> view_<name>.usda out.png
"""
import argparse
import math
import os
import sys

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "usdview_lod"))

from pxr import Gf, Sdf, Usd, UsdGeom  # noqa: E402

import duerer_lod  # noqa: E402


def vec(s):
    return Gf.Vec3d(*[float(v) for v in s.split(",")])


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("stage")
    ap.add_argument("name")
    ap.add_argument("--eye", required=True, type=vec)
    ap.add_argument("--target", required=True, type=vec)
    ap.add_argument("--lens", type=float, default=24.0)
    ap.add_argument("--pixels", type=float, default=None, help="screen-space LOD: max projected cell size in px (default: authored distances)")
    ap.add_argument("--height", type=int, default=1080, help="image height in px for --pixels")
    ap.add_argument("--base", default="world.usda", help="layer to put the selection over (world_cycles.usda for Cycles)")
    a = ap.parse_args()

    stage = Usd.Stage.Open(a.stage)
    sw = duerer_lod.LodSwitcher(stage, hysteresis=0.0)
    out_dir = os.path.dirname(os.path.abspath(a.stage))
    lod_path = os.path.join(out_dir, "lod_%s.usda" % a.name)
    layer = Sdf.Layer.CreateNew(lod_path)
    screen = None
    if a.pixels:
        vfov = 2 * math.degrees(math.atan(20.25 / (2 * a.lens)))  # camera below: 20.25 mm vertical aperture
        screen = (vfov, a.height, a.pixels)
    sw.update(a.eye, layer, screen)

    # camera prim in the same layer
    cam_stage = Usd.Stage.Open(layer)
    cam = UsdGeom.Camera.Define(cam_stage, "/DuererCam_%s" % a.name)
    view = Gf.Matrix4d().SetLookAt(a.eye, a.target, Gf.Vec3d(0, 1, 0))
    cam.AddTransformOp().Set(view.GetInverse())
    cam.CreateFocalLengthAttr(a.lens)
    cam.CreateHorizontalApertureAttr(36.0)
    cam.CreateVerticalApertureAttr(20.25)
    cam.CreateClippingRangeAttr(Gf.Vec2f(0.5, 20000))
    layer.Save()

    view_path = os.path.join(out_dir, "view_%s.usda" % a.name)
    v = Sdf.Layer.CreateNew(view_path)
    v.subLayerPaths.append("./lod_%s.usda" % a.name)
    v.subLayerPaths.append("./" + a.base)
    v.defaultPrim = "World"
    v.Save()
    print("levels (index: chunks):", sw.histogram())
    print("wrote", lod_path, "and", view_path)


if __name__ == "__main__":
    main()
