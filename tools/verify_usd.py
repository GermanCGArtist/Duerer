"""Validate a Duerer export with pxr (usd-core).

usage: python verify_usd.py <world.usda> [x1 z1 x2 z2]

Runs the usdchecker compliance checks (UsdUtils.ComplianceChecker), prints prim/mesh
counts and the composed world bounding box, and (if a block box is given) checks
that the X/Z extent matches it exactly. Exit code 1 on any failure.
"""
import json
import sys

from pxr import Gf, Usd, UsdGeom, UsdShade, UsdUtils


def main():
    path = sys.argv[1]
    expect = [int(v) for v in sys.argv[2:6]] if len(sys.argv) >= 6 else None
    ok = True

    if hasattr(UsdUtils, "ComplianceChecker"):
        checker = UsdUtils.ComplianceChecker(arkit=False, skipARKitRootLayerCheck=True, rootPackageOnly=False, skipVariants=False, verbose=False)
        checker.CheckCompliance(path)
        errors, failed, warnings = checker.GetErrors(), checker.GetFailedChecks(), checker.GetWarnings()
        engine = "UsdUtils.ComplianceChecker"
    else:
        # USD >= 26: usdchecker is built on the UsdValidation framework.
        from pxr import UsdValidation as V
        validators = V.ValidationRegistry().GetOrLoadAllValidators()
        res = V.ValidationContext(validators).Validate(Usd.Stage.Open(path))
        errors = [f"{e.GetName()}: {e.GetMessage()}" for e in res if e.GetType() == V.ValidationErrorType.Error]
        warnings = [f"{e.GetName()}: {e.GetMessage()}" for e in res if e.GetType() == V.ValidationErrorType.Warn]
        failed = []
        engine = f"UsdValidation ({len(validators)} validators)"
    print(f"usdchecker [{engine}]: {len(errors)} errors, {len(failed)} failed checks, {len(warnings)} warnings")
    for e in (errors + failed)[:20]:
        print("  FAIL:", e)
    for w in warnings[:10]:
        print("  WARN:", w)
    if errors or failed:
        ok = False

    stage = Usd.Stage.Open(path)
    print("upAxis:", UsdGeom.GetStageUpAxis(stage), "metersPerUnit:", UsdGeom.GetStageMetersPerUnit(stage))
    prims = list(stage.Traverse())
    meshes = [p for p in prims if p.IsA(UsdGeom.Mesh)]
    # chunk prims: /World/Chunks/c_X_Z or (streaming LOD exports) /World/Regions/r_X_Z/c_X_Z
    chunks = [p for p in prims if p.GetName().startswith("c_") and p.GetParent() and (p.GetParent().GetName() == "Chunks" or p.GetParent().GetParent().GetName() == "Regions")]
    mats = [p for p in prims if p.IsA(UsdShade.Material)]
    faces = 0
    unbound = 0
    empty = 0
    for m in meshes:
        n = len(UsdGeom.Mesh(m).GetFaceVertexCountsAttr().Get() or [])
        faces += n
        if n == 0:
            empty += 1
        mat, _ = UsdShade.MaterialBindingAPI(m).ComputeBoundMaterial()
        if not mat:
            unbound += 1
    print(f"prims: {len(prims)}  chunks: {len(chunks)}  meshes: {len(meshes)}  materials: {len(mats)}  faces: {faces}")
    print(f"meshes without resolvable material: {unbound}  empty meshes: {empty}")
    if unbound or empty or not meshes:
        ok = False

    cache = UsdGeom.BBoxCache(Usd.TimeCode.Default(), [UsdGeom.Tokens.default_])
    box = cache.ComputeWorldBound(stage.GetPseudoRoot()).ComputeAlignedRange()
    lo, hi = box.GetMin(), box.GetMax()
    print(f"bbox min ({lo[0]:g}, {lo[1]:g}, {lo[2]:g})  max ({hi[0]:g}, {hi[1]:g}, {hi[2]:g})  size ({hi[0]-lo[0]:g}, {hi[1]-lo[1]:g}, {hi[2]-lo[2]:g})")
    result = {"errors": len(errors) + len(failed), "warnings": len(warnings), "prims": len(prims), "chunks": len(chunks),
              "meshes": len(meshes), "materials": len(mats), "faces": faces, "bbox_min": list(lo), "bbox_max": list(hi)}
    if expect:
        x1, z1, x2, z2 = expect
        want_lo, want_hi = (min(x1, x2), min(z1, z2)), (max(x1, x2) + 1, max(z1, z2) + 1)
        got_lo, got_hi = (lo[0], lo[2]), (hi[0], hi[2])
        # Block models may legitimately reach a little outside their cell (wall torches lean
        # 1/16 into the supporting block). Coordinate/axis bugs are off by >= 1 block.
        dev = max(abs(a - b) for a, b in zip(want_lo + want_hi, got_lo + got_hi))
        match = dev <= 0.5
        label = "MATCH" if dev < 1e-4 else (f"MATCH (model overhang {dev:.4f} blocks)" if match else f"MISMATCH (off by {dev:g})")
        print(f"expected X {want_lo[0]}..{want_hi[0]}  Z {want_lo[1]}..{want_hi[1]}  -> {label}")
        result["bbox_match"] = match
        result["bbox_max_deviation"] = dev
        if not match:
            ok = False
    print("RESULT:", "PASS" if ok else "FAIL")
    print(json.dumps(result))
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
