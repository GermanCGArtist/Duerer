"""Camera-driven LOD switching for stages with UsdLod roots (as written by `duerer export --lod`).

USD 26.08 ships the UsdLod schemas, but Hydra does not evaluate them yet ("Hydra support is under
development", OpenUSD 26.08 release notes). This module does what the schema asks an LOD-aware
renderer to do: for every prim with LODRootAPI, take its distance heuristic (domain "imaging" or
"hydra:imaging"), compute the LOD index for a viewpoint with the official UsdLod query, and show
that item while hiding its siblings. Visibility is written into a layer the caller chooses
(usdview: the session layer), so the scene files on disk are never modified.
"""

from pxr import Gf, Sdf, Usd, UsdGeom, UsdLod

DOMAINS = ("hydra:imaging", "imaging")


class _Root(object):
    __slots__ = ("path", "items", "query", "xform", "dist", "index")

    def __init__(self, path, items, query, xform):
        self.path = path
        self.items = items
        self.query = query
        self.xform = xform
        self.dist = None
        self.index = None


class LodSwitcher(object):
    """Collects LOD roots once; `update(viewpoint, layer)` switches items in `layer`."""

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
            if query is None:
                continue
            items = [c.GetPath() for c in prim.GetChildren()]
            if items:
                self.roots.append(_Root(prim.GetPath(), items, query, cache.GetLocalToWorldTransform(prim)))

    def compute(self, viewpoint):
        """LOD index per root for a viewpoint (Gf.Vec3d in stage space)."""
        out = {}
        for r in self.roots:
            if r.dist is None:
                d = r.query.ComputeDistance(viewpoint, r.xform)
            else:
                d = r.query.ComputeDistance(viewpoint, r.xform, r.dist, self.hysteresis)
            r.dist = d
            idx = int(round(r.query.ComputeLOD(d)))
            out[r.path] = max(0, min(idx, len(r.items) - 1))
        return out

    def update(self, viewpoint, layer):
        """Evaluate and write visibility for roots whose index changed. Returns #changed roots."""
        sel = self.compute(Gf.Vec3d(*viewpoint))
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
