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
    """An 8x8-chunk tile. `loaded_chunks`: chunk paths whose payload is loaded. `shown`: chunks visible
    and overview hidden (only when all chunks are loaded). `written`: the state last written to the
    session layer (None = nothing written yet)."""

    __slots__ = ("key", "chunks", "lo", "hi", "overview", "loaded_chunks", "shown", "written")

    def __init__(self, key):
        self.key = key
        self.chunks = []
        self.lo = [float("inf")] * 3
        self.hi = [float("-inf")] * 3
        self.overview = None
        self.loaded_chunks = set()
        self.shown = False
        self.written = None

    @property
    def loaded(self):
        return len(self.loaded_chunks) == len(self.chunks)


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
        self.pending = False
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
            t.loaded_chunks = set(p for p in t.chunks if stage.GetPrimAtPath(p).IsLoaded())
            t.shown = t.loaded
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

    @staticmethod
    def _vis(layer, path, value):
        """Author visibility `value` on `path` in `layer`, or remove the opinion (value None)."""
        spec = layer.GetPrimAtPath(path) if value is None else Sdf.CreatePrimInLayer(layer, path)
        if spec is None:
            return
        attr = spec.attributes.get("visibility")
        if value is None:
            if attr is not None:
                spec.RemoveProperty(attr)
            return
        if attr is None:
            attr = Sdf.AttributeSpec(spec, "visibility", Sdf.ValueTypeNames.Token)
        attr.default = value

    def _write_tile(self, layer, t):
        """Chunks visible + overview tile hidden when shown; else chunks hidden + overview visible."""
        if t.written == t.shown:
            return
        for p in t.loaded_chunks:
            self._vis(layer, p, None if t.shown else "invisible")
        if t.overview is not None:
            self._vis(layer, t.overview, "invisible" if t.shown else None)
        t.written = t.shown

    def stream(self, viewpoint, layer, vfov_deg, height_px, load_px=6.0, budget=24, chunks_per_step=64, max_loaded=None):
        """Stream chunk payloads around the camera with as little Hydra work as possible.

        Loading or unloading payloads is expensive in Hydra (measured: ~0.7 s to load and ~2.7 s to
        unload one 64-chunk tile), visibility changes are cheap. So:
          * the nearest `budget` tiles whose overview cells would appear larger than `load_px` are
            *wanted*; wanted tiles that are fully loaded are shown, all others show the overview;
          * at most `chunks_per_step` chunk payloads are loaded per call (nearest wanted tile first),
            invisible until their tile is complete, then the tile swaps from overview to chunks.
            Every load/unload costs a roughly fixed ~0.4-0.7 s in Storm (draw batches are rebuilt), so
            callers pass 0 while the camera moves and load a whole tile per call when it rests;
          * tiles are only unloaded when more than `max_loaded` (default 3x budget) are loaded, the
            farthest one per call.
        Returns (#chunks loaded, #tiles unloaded, #tiles whose visibility changed); `self.pending` says
        whether loads/unloads are still outstanding."""
        if not self.streaming:
            self.pending = False
            return 0, 0, 0
        if max_loaded is None:
            max_loaded = 3 * budget
        v = Gf.Vec3d(*viewpoint)
        dist = {}
        cand = []
        for t in self.tiles.values():
            d = _box_distance(t.lo, t.hi, v)
            dist[t.key] = d
            px = OVERVIEW_CELL * _px_per_block(d, vfov_deg, height_px)
            if px > load_px * ((1.0 - HYSTERESIS) if t.shown else 1.0):
                cand.append((d, t.key))
        cand.sort()
        want = [self.tiles[k] for _, k in cand[:budget]]
        wanted = set(t.key for t in want)

        # 1) load a few chunks of the nearest incomplete wanted tiles (hidden until complete)
        todo = []
        for t in want:
            if not t.loaded:
                todo += [p for p in t.chunks if p not in t.loaded_chunks]
                if len(todo) >= chunks_per_step:
                    break
        todo = todo[:chunks_per_step]
        if todo:
            with Sdf.ChangeBlock():
                for p in todo:
                    self._vis(layer, p, "invisible")
            self.stage.LoadAndUnload(todo, [])
            by_path = {}
            for t in want:
                for p in t.chunks:
                    by_path[p] = t
            for p in todo:
                t = by_path[p]
                t.loaded_chunks.add(p)
                c = self.stage.GetPrimAtPath(p)
                if c and c.IsLoaded():
                    self._add_chunk(c)

        # 2) unload the farthest unwanted tile if over the high-water mark
        unloaded = 0
        loaded = [t for t in self.tiles.values() if t.loaded_chunks]
        if len(loaded) > max_loaded and chunks_per_step > 0:
            far = max((t for t in loaded if t.key not in wanted), key=lambda t: dist[t.key], default=None)
            if far is not None:
                paths = list(far.loaded_chunks)
                self.stage.LoadAndUnload([], paths)
                with Sdf.ChangeBlock():
                    for p in paths:
                        self._roots.pop(p.AppendChild("Lod"), None)
                        self._vis(layer, p, None)
                    if far.overview is not None:
                        self._vis(layer, far.overview, None)
                far.loaded_chunks = set()
                far.shown = False
                far.written = None
                unloaded = 1

        # 3) cheap visibility swaps
        changed = 0
        with Sdf.ChangeBlock():
            for t in self.tiles.values():
                t.shown = t.key in wanted and t.loaded
                if t.written != t.shown and (t.loaded_chunks or t.written is not None):
                    self._write_tile(layer, t)
                    changed += 1
        n_loaded = sum(1 for t in self.tiles.values() if t.loaded_chunks)
        self.pending = any(not t.loaded for t in want) or n_loaded > max_loaded
        return len(todo), unloaded, changed

    def loaded_tiles(self):
        return sum(1 for t in self.tiles.values() if t.loaded)

    def shown_tiles(self):
        return sum(1 for t in self.tiles.values() if t.shown)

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
                for p in t.loaded_chunks:
                    self._vis(layer, p, None)
                if t.overview is not None:
                    self._vis(layer, t.overview, None)
                t.written = None
        self.show_overview(layer, False)

    def histogram(self):
        h = {}
        for r in self._roots.values():
            h[r.index] = h.get(r.index, 0) + 1
        return dict(sorted(h.items(), key=lambda kv: (kv[0] is None, kv[0])))
