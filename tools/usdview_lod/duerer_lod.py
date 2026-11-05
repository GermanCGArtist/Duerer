"""Camera-driven LOD switching and chunk streaming for Duerer stages.

USD 26.08 ships the UsdLod schemas, but Hydra does not evaluate them yet ("Hydra support is under
development", OpenUSD 26.08 release notes). This module does what the schema asks an LOD-aware
renderer to do: for every prim with LODRootAPI choose an item and show it while hiding its siblings.
Visibility is written into a layer the caller chooses (usdview: the session layer), so the scene
files on disk are never modified.

Streaming (LOD exports since v0.1.12): every chunk (/World/Regions/r_X_Z/c_X_Z) is a payload and
/World/Overview/r_X_Z/t_X_Z holds the coarsest level merged per 8x8-chunk tile. `stream(...)` loads the chunk payloads of the tiles
nearest to the camera (within a budget), unloads far ones, and shows the overview tile wherever
the chunks are not loaded. Open the stage unloaded (`usdview --unloaded`) so nothing else is read.

Two LOD selection modes for loaded chunks:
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
OVERVIEW_CELL = 8.0  # cell size (blocks) of the overview geometry (= coarsest LOD)


def _factor(name):
    """Cell size in blocks of an LOD item: full = 1, lodN = 2^N."""
    if name.startswith("lod") and name[3:].isdigit():
        return float(2 ** int(name[3:]))
    return 1.0


def _box_distance(lo, hi, v):
    d2 = 0.0
    for i in range(3):
        if v[i] < lo[i]:
            d2 += (lo[i] - v[i]) ** 2
        elif v[i] > hi[i]:
            d2 += (v[i] - hi[i]) ** 2
    return math.sqrt(d2)


def _px_per_block(d, vfov_deg, height_px):
    if d <= 1e-6:
        return float("inf")
    return height_px / (2.0 * d * math.tan(math.radians(vfov_deg) / 2.0))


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


class _Tile(object):
    __slots__ = ("key", "chunks", "lo", "hi", "overview", "loaded")

    def __init__(self, key):
        self.key = key
        self.chunks = []
        self.lo = [float("inf")] * 3
        self.hi = [float("-inf")] * 3
        self.overview = None
        self.loaded = False


def _box(chunk):
    """World box of a chunk prim from Duerer's customData, or None."""
    cd = chunk.GetCustomData()
    x0, z0, y0, y1 = cd.get("chunkX"), cd.get("chunkZ"), cd.get("yMin"), cd.get("yMax")
    if None in (x0, z0, y0, y1):
        return None
    return [x0 * 16.0, float(y0), z0 * 16.0], [x0 * 16.0 + 16, float(y1), z0 * 16.0 + 16]


class LodSwitcher(object):
    """Collects LOD roots of loaded chunks; `update(...)` switches items, `stream(...)` loads tiles."""

    def __init__(self, stage, hysteresis=4.0):
        self.stage = stage
        self.hysteresis = hysteresis
        self._roots = {}
        self.tiles = {}
        self.streaming = False
        self.cache = UsdGeom.XformCache(Usd.TimeCode.Default())
        # Chunk prims: /World/Regions/r_X_Z/c_X_Z (streaming exports, v0.1.12) or /World/Chunks/c_X_Z.
        # The default predicate hides unloaded prims, so filter explicitly.
        pred = Usd.PrimIsActive & Usd.PrimIsDefined & ~Usd.PrimIsAbstract
        parents = []
        regions = stage.GetPrimAtPath("/World/Regions")
        if regions:
            parents += list(regions.GetFilteredChildren(pred))
        if stage.GetPrimAtPath("/World/Chunks"):
            parents.append(stage.GetPrimAtPath("/World/Chunks"))
        if not parents:
            # not a Duerer stage: every LOD root anywhere
            for prim in stage.Traverse():
                if prim.HasAPI(UsdLod.RootAPI):
                    self._add_root(prim, None)
            return
        for parent in parents:
            for c in parent.GetFilteredChildren(pred):
                if c.HasAuthoredPayloads():
                    self.streaming = True
                    cd = c.GetCustomData()
                    key = (cd.get("tileX"), cd.get("tileZ"))
                    box = _box(c)
                    if None not in key and box:
                        t = self.tiles.get(key)
                        if t is None:
                            t = self.tiles[key] = _Tile(key)
                        t.chunks.append(c.GetPath())
                        for i in range(3):
                            t.lo[i] = min(t.lo[i], box[0][i])
                            t.hi[i] = max(t.hi[i], box[1][i])
                if c.IsLoaded():
                    self._add_chunk(c)
        for t in self.tiles.values():
            t.loaded = all(stage.GetPrimAtPath(p).IsLoaded() for p in t.chunks)
        # overview tiles: /World/Overview/r_X_Z/t_X_Z with customData tileX/tileZ
        overview = stage.GetPrimAtPath("/World/Overview")
        for r in (overview.GetChildren() if overview else []):
            for tp in r.GetChildren():
                cd = tp.GetCustomData()
                t = self.tiles.get((cd.get("tileX"), cd.get("tileZ")))
                if t is not None:
                    t.overview = tp.GetPath()

    @property
    def roots(self):
        return list(self._roots.values())

    # ---- roots --------------------------------------------------------------------------

    def _add_chunk(self, chunk):
        lod = chunk.GetChild("Lod")
        if lod and lod.HasAPI(UsdLod.RootAPI):
            self._add_root(lod, _box(chunk))

    def _add_root(self, prim, box):
        api = UsdLod.RootAPI(prim)
        query = None
        for target in api.GetLodHeuristicsRel().GetTargets():
            h = UsdLod.DistanceHeuristic(self.stage.GetPrimAtPath(target))
            if h and h.GetLodDomainAttr().Get() in DOMAINS:
                query = h.CreateDistanceHeuristicQuery()
                break
        children = prim.GetChildren()
        if not children:
            return
        xform = self.cache.GetLocalToWorldTransform(prim)
        if box is None:
            # world-space box of the full-detail item from the authored mesh extents
            # (BBoxCache would skip invisible items)
            lo = [float("inf")] * 3
            hi = [float("-inf")] * 3
            for p in Usd.PrimRange(children[0]):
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
            box = (lo, hi)
        self._roots[prim.GetPath()] = _Root(prim.GetPath(), [c.GetPath() for c in children], [_factor(c.GetName()) for c in children], query, xform, box[0], box[1])

    # ---- streaming ----------------------------------------------------------------------

    def show_overview(self, layer, on=True):
        """Make /World/Overview visible (authored invisible for stages that load everything)."""
        if not self.stage.GetPrimAtPath("/World/Overview"):
            return
        spec = Sdf.CreatePrimInLayer(layer, "/World/Overview")
        attr = spec.attributes.get("visibility")
        if on:
            if attr is None:
                attr = Sdf.AttributeSpec(spec, "visibility", Sdf.ValueTypeNames.Token)
            attr.default = "inherited"
        elif attr is not None:
            spec.RemoveProperty(attr)

    def stream(self, viewpoint, layer, vfov_deg, height_px, load_px=6.0, budget=24, per_step=2):
        """Load the chunks of the nearest tiles whose overview cells would appear larger than
        `load_px` pixels (at most `budget` tiles, `per_step` new tiles per call), unload the others,
        and show the overview tile where chunks are not loaded. Returns (#loaded, #unloaded) tiles."""
        if not self.streaming:
            return 0, 0
        v = Gf.Vec3d(*viewpoint)
        cand = []
        for t in self.tiles.values():
            d = _box_distance(t.lo, t.hi, v)
            px = OVERVIEW_CELL * _px_per_block(d, vfov_deg, height_px)
            if px > load_px * ((1.0 - HYSTERESIS) if t.loaded else 1.0):
                cand.append((d, t.key))
        cand.sort()
        want = set(k for _, k in cand[:budget])
        to_load = [self.tiles[k] for _, k in cand[:budget] if not self.tiles[k].loaded][:per_step]
        to_unload = [t for t in self.tiles.values() if t.loaded and t.key not in want]
        if not to_load and not to_unload:
            return 0, 0
        self.stage.LoadAndUnload(
            [p for t in to_load for p in t.chunks], [p for t in to_unload for p in t.chunks])
        for t in to_unload:
            t.loaded = False
            for p in t.chunks:
                self._roots.pop(p.AppendChild("Lod"), None)
        for t in to_load:
            t.loaded = True
            for p in t.chunks:
                c = self.stage.GetPrimAtPath(p)
                if c and c.IsLoaded():
                    self._add_chunk(c)
        with Sdf.ChangeBlock():
            for t in to_load + to_unload:
                if t.overview is None:
                    continue
                spec = Sdf.CreatePrimInLayer(layer, t.overview)
                attr = spec.attributes.get("visibility")
                if t.loaded:
                    if attr is None:
                        attr = Sdf.AttributeSpec(spec, "visibility", Sdf.ValueTypeNames.Token)
                    attr.default = "invisible"
                elif attr is not None:
                    spec.RemoveProperty(attr)
        return len(to_load), len(to_unload)

    def loaded_tiles(self):
        return sum(1 for t in self.tiles.values() if t.loaded)

    # ---- selection ----------------------------------------------------------------------

    def _screen_index(self, r, viewpoint, vfov_deg, height_px, max_px):
        d = _box_distance(r.lo, r.hi, viewpoint)
        if d <= 1e-6:
            return 0
        k = _px_per_block(d, vfov_deg, height_px)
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
        for r in self._roots.values():
            idx = self._screen_index(r, v, *screen) if screen else self._distance_index(r, v)
            out[r.path] = max(0, min(idx, len(r.items) - 1))
        return out

    def update(self, viewpoint, layer, screen=None):
        """Evaluate and write visibility for roots whose index changed. Returns #changed roots."""
        sel = self.compute(viewpoint, screen)
        changed = [r for r in self._roots.values() if r.index != sel[r.path]]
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
        """Remove all visibility opinions this switcher wrote (LOD items and overview tiles)."""
        with Sdf.ChangeBlock():
            for r in self._roots.values():
                for item in r.items:
                    spec = layer.GetPrimAtPath(item)
                    if spec and "visibility" in spec.attributes:
                        spec.RemoveProperty(spec.attributes["visibility"])
                r.index = None
                r.dist = None
            for t in self.tiles.values():
                spec = layer.GetPrimAtPath(t.overview) if t.overview else None
                if spec and "visibility" in spec.attributes:
                    spec.RemoveProperty(spec.attributes["visibility"])
        self.show_overview(layer, False)

    def histogram(self):
        h = {}
        for r in self._roots.values():
            h[r.index] = h.get(r.index, 0) + 1
        return dict(sorted(h.items(), key=lambda kv: (kv[0] is None, kv[0])))
