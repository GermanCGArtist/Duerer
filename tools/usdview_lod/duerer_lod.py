"""Camera-driven LOD switching for stages with UsdLod roots (as written by `duerer export --lod`).

USD 26.08 ships the UsdLod schemas, but Hydra does not evaluate them yet ("Hydra support is under
development", OpenUSD 26.08 release notes). This module does what the schema asks an LOD-aware
renderer to do: for every prim with LODRootAPI choose an item and show it while hiding its siblings.
Visibility is written into a layer the caller chooses (usdview: the session layer), so the scene
files on disk are never modified.

Two selection modes:
  * screen space (default): pick the coarsest level whose cells project to at most `max_px` pixels
    for the current camera (field of view, viewport height) and the distance to the chunk's
    bounding box. Switches happen when a level change is (almost) invisible, so popping is minimal.
  * distance: the authored UsdLod `LODDistanceHeuristic` (domain "imaging"), as exported.
Both use hysteresis so chunks do not flicker at a threshold.
"""

import math

from pxr import Gf, Sdf, Usd, UsdGeom, UsdLod

DOMAINS = ("hydra:imaging", "imaging")
HYSTERESIS = 0.2  # +-20 % around the pixel threshold


def _factor(name):
    """Cell size in blocks of an LOD item: full = 1, lodN = 2^N."""
    if name.startswith("lod") and name[3:].isdigit():
        return float(2 ** int(name[3:]))
    return 1.0


class _Root(object):
    __slots__ = ("path", "items", "factors", "query", "xform", "lo", "hi", "dist", "index")

    def __init__(self, path, items, factors, query, xform, lo, hi):
        self.path = path
        self.items = items
        self.factors = factors
        self.query = query
        self.xform = xform
        self.lo = lo
        self.hi = hi
        self.dist = None
        self.index = None


class LodSwitcher(object):
    """Collects LOD roots once; `update(...)` switches items in a layer."""

    def __init__(self, stage, hysteresis=4.0):
        self.stage = stage
        self.hysteresis = hysteresis
        self.roots = []
        cache = UsdGeom.XformCache(Usd.TimeCode.Default())
        for prim in stage.Traverse():
            if not prim.HasAPI(UsdLod.RootAPI):
                continue
            api = UsdLod.RootAPI(prim)
            query = None
            for target in api.GetLodHeuristicsRel().GetTargets():
                h = UsdLod.DistanceHeuristic(stage.GetPrimAtPath(target))
                if h and h.GetLodDomainAttr().Get() in DOMAINS:
                    query = h.CreateDistanceHeuristicQuery()
                    break
            children = prim.GetChildren()
            if not children:
                continue
            xform = cache.GetLocalToWorldTransform(prim)
            lo = [float("inf")] * 3
            hi = [float("-inf")] * 3
            chunk = prim.GetParent()
            y0, y1 = chunk.GetCustomDataByKey("yMin"), chunk.GetCustomDataByKey("yMax")
            x0 = chunk.GetCustomDataByKey("chunkX")
            z0 = chunk.GetCustomDataByKey("chunkZ")
            if None not in (y0, y1, x0, z0):
                # fast path: Duerer writes the chunk's height range into customData
                lo, hi = [x0 * 16.0, float(y0), z0 * 16.0], [x0 * 16.0 + 16, float(y1), z0 * 16.0 + 16]
            # otherwise: world-space box of the full-detail item from the authored mesh extents
            # (BBoxCache would skip invisible items)
            for p in (Usd.PrimRange(children[0]) if lo[0] == float("inf") else []):
                ext = p.GetAttribute("extent").Get() if p.IsA(UsdGeom.Boundable) else None
                if ext:
                    for corner in ext:
                        w = xform.Transform(Gf.Vec3d(corner))
                        for i in range(3):
                            lo[i] = min(lo[i], w[i])
                            hi[i] = max(hi[i], w[i])
            if lo[0] == float("inf"):
                c = xform.ExtractTranslation()
                lo, hi = [c[0], c[1], c[2]], [c[0] + 16, c[1] + 1, c[2] + 16]
            self.roots.append(_Root(prim.GetPath(), [c.GetPath() for c in children], [_factor(c.GetName()) for c in children], query, xform, lo, hi))

    # ---- selection ----------------------------------------------------------------------

    def _box_distance(self, r, v):
        d2 = 0.0
        for i in range(3):
            if v[i] < r.lo[i]:
                d2 += (r.lo[i] - v[i]) ** 2
            elif v[i] > r.hi[i]:
                d2 += (v[i] - r.hi[i]) ** 2
        return math.sqrt(d2)

    def _screen_index(self, r, viewpoint, vfov_deg, height_px, max_px):
        d = self._box_distance(r, viewpoint)
        if d <= 1e-6:
            return 0
        k = height_px / (2.0 * d * math.tan(math.radians(vfov_deg) / 2.0))  # pixels per block
        px = [f * k for f in r.factors]
        cur = r.index if r.index is not None else 0
        cur = min(cur, len(px) - 1)
        # coarsen while the next level's cells are clearly below the threshold
        while cur + 1 < len(px) and px[cur + 1] <= max_px * (1.0 - HYSTERESIS):
            cur += 1
        # refine while this level's cells are clearly above it
        while cur > 0 and px[cur] > max_px * (1.0 + HYSTERESIS):
            cur -= 1
        return cur

    def _distance_index(self, r, viewpoint):
        if r.query is None:
            return 0
        if r.dist is None:
            d = r.query.ComputeDistance(viewpoint, r.xform)
        else:
            d = r.query.ComputeDistance(viewpoint, r.xform, r.dist, self.hysteresis)
        r.dist = d
        return int(round(r.query.ComputeLOD(d)))

    def compute(self, viewpoint, screen=None):
        """LOD index per root. `screen` = (vfov_degrees, viewport_height_px, max_px) selects
        screen-space mode; None uses the authored distance heuristics."""
        v = Gf.Vec3d(*viewpoint)
        out = {}
        for r in self.roots:
            idx = self._screen_index(r, v, *screen) if screen else self._distance_index(r, v)
            out[r.path] = max(0, min(idx, len(r.items) - 1))
        return out

    def update(self, viewpoint, layer, screen=None):
        """Evaluate and write visibility for roots whose index changed. Returns #changed roots."""
        sel = self.compute(viewpoint, screen)
        changed = [r for r in self.roots if r.index != sel[r.path]]
        if not changed:
            return 0
        with Sdf.ChangeBlock():
            for r in changed:
                idx = sel[r.path]
                for i, item in enumerate(r.items):
                    spec = Sdf.CreatePrimInLayer(layer, item)
                    attr = spec.attributes.get("visibility")
                    if attr is None:
                        attr = Sdf.AttributeSpec(spec, "visibility", Sdf.ValueTypeNames.Token)
                    attr.default = "inherited" if i == idx else "invisible"
                r.index = idx
        return len(changed)

    def clear(self, layer):
        """Remove all visibility opinions this switcher wrote."""
        with Sdf.ChangeBlock():
            for r in self.roots:
                for item in r.items:
                    spec = layer.GetPrimAtPath(item)
                    if spec and "visibility" in spec.attributes:
                        spec.RemoveProperty(spec.attributes["visibility"])
                r.index = None
                r.dist = None

    def histogram(self):
        h = {}
        for r in self.roots:
            h[r.index] = h.get(r.index, 0) + 1
        return dict(sorted(h.items(), key=lambda kv: (kv[0] is None, kv[0])))
