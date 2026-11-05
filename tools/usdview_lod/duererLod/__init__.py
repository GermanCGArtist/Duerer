"""usdview plugin: "Dürer LOD" menu with live, camera-driven LOD switching.

Launch with tools/usdview_lod.sh (sets PXR_PLUGINPATH_NAME and PYTHONPATH, opens the stage
unloaded and starts Live LOD). For LOD exports since v0.1.12 Live LOD also streams chunks: the
tiles nearest to the camera are loaded (budget in the menu), the rest shows the merged overview.
"""

import os

from pxr import Tf
from pxr.Usdviewq.plugin import PluginContainer


def _status(api, msg):
    try:
        api.qMainWindow.statusBar().showMessage(msg, 4000)
    except Exception:
        print(msg)


class _Live(object):
    """Polls the viewport camera and updates LOD visibility in the session layer."""

    def __init__(self):
        self.switcher = None
        self.stage = None
        self.timer = None
        self.last = None
        self.max_px = 3.0  # screen-space LOD error; None = authored distance heuristics
        self.budget = 24  # loaded tiles (8x8 chunks each) for streaming exports

    def _ensure(self, api):
        import duerer_lod

        if self.switcher is None or self.stage is not api.stage:
            self.stage = api.stage
            self.switcher = duerer_lod.LodSwitcher(api.stage)
            self.last = None
        return self.switcher

    def _camera(self, api):
        """(position, vertical fov in degrees, viewport height in px, view matrix) or None."""
        from pxr import Gf

        try:
            cam = api.currentGfCamera
        except Exception:
            cam = None  # viewport not ready yet (usdview raises instead of returning None)
        if cam is None:
            return None
        p = cam.frustum.GetPosition()
        fov = cam.GetFieldOfView(Gf.Camera.FOVVertical)
        m = cam.transform
        rot = tuple(round(m[i][j], 3) for i in range(3) for j in range(3))
        return (p[0], p[1], p[2]), fov, max(1, api.viewportSize[1]), rot

    def tick(self, api, force=False):
        """Every 250 ms. While the camera moves only cheap visibility changes happen (LOD levels,
        overview/chunk swaps of loaded tiles); chunk payloads are loaded, one tile per tick, only
        while the camera rests, because each load stalls Storm for ~0.5 s."""
        if api.stage is None:
            return  # no stage (closing / reloading)
        sw = self._ensure(api)
        cam = self._camera(api)
        if cam is None:
            return
        pos, fov, height, rot = cam
        state = (pos, round(fov, 2), height, self.max_px, self.budget, rot)
        moved = force or self.last is None or self.last[1:] != state[1:] or sum((a - b) ** 2 for a, b in zip(pos, self.last[0])) >= 1.0
        if not moved and not sw.pending:
            return  # nothing to do
        self.last = state
        layer = api.stage.GetSessionLayer()
        # moving: no loads (keeps navigation at static-frame speed); resting: one tile per tick
        loaded, unloaded, swapped = sw.stream(pos, layer, fov, height, budget=self.budget, chunks_per_step=0 if (moved and not force) else 64)
        screen = (fov, height, self.max_px) if self.max_px else None
        n = sw.update(pos, layer, screen)
        if n or loaded or unloaded or swapped:
            msg = "Duerer LOD: %d chunks switched, levels %s" % (n, sw.histogram())
            if sw.streaming:
                msg += ", tiles shown %d, loaded %d of %d (budget %d)%s" % (
                    sw.shown_tiles(), sw.loaded_tiles(), len(sw.tiles), self.budget, ", loading…" if sw.pending else "")
            _status(api, msg)

    def toggle(self, api):
        from pxr.Usdviewq.qt import QtCore

        if self.timer is not None:
            self.timer.stop()
            self.timer = None
            _status(api, "Duerer LOD: live switching OFF")
            return
        if api.stage is None:
            return
        self._ensure(api).show_overview(api.stage.GetSessionLayer(), True)
        self.timer = QtCore.QTimer(api.qMainWindow)
        self.timer.timeout.connect(lambda: self.tick(api))
        self.timer.start(250)
        self.tick(api, force=True)
        sw = self.switcher
        extra = (", streaming %d tiles" % len(sw.tiles)) if sw.streaming else ""
        _status(api, "Duerer LOD: live switching ON (%d LOD roots%s)" % (len(sw.roots), extra))

    def once(self, api):
        self.tick(api, force=True)

    def set_error(self, px):
        def run(api):
            self.max_px = px
            mode = ("screen space, %g px" % px) if px else "authored distances"
            _status(api, "Duerer LOD: %s" % mode)
            self.tick(api, force=True)

        return run

    def set_budget(self, n):
        def run(api):
            self.budget = n
            _status(api, "Duerer LOD: chunk budget %d tiles (%d chunks)" % (n, n * 64))
            self.tick(api, force=True)

        return run

    def clear(self, api):
        if self.timer is not None:
            self.toggle(api)
        sw = self._ensure(api)
        sw.clear(api.stage.GetSessionLayer())
        _status(api, "Duerer LOD: session overrides cleared (static selection active)")


_LIVE = _Live()

# Cycles presets (usdview's Hydra Settings dialog does not scroll on small screens).
_PRESETS = {
    "preview": {"cycles:samples": 16, "cycles:integrator:max_bounce": 3, "cycles:integrator:transparent_max_bounce": 16},
    "interactive": {"cycles:samples": 64, "cycles:integrator:max_bounce": 6, "cycles:integrator:transparent_max_bounce": 32},
    "final": {"cycles:samples": 512, "cycles:integrator:max_bounce": 12, "cycles:integrator:transparent_max_bounce": 64},
}


def _stage_view(api):
    # usdview keeps the viewport private; UsdviewApi has no setter for renderer settings.
    return getattr(api, "_UsdviewApi__appController")._stageView


def _apply_preset(name):
    def run(api):
        view = _stage_view(api)
        for k, v in _PRESETS[name].items():
            view.SetRendererSetting(k, v)
        # use the stage's sun + sky (lights.usda) instead of usdview's flat camera headlight
        try:
            api.dataModel.viewSettings.ambientLightOnly = False
        except Exception:
            pass
        dev = view.GetRendererSetting("cycles:device")
        _status(api, "Cycles preset '%s' applied (device: %s)" % (name, dev))

    return run


class DuererLodContainer(PluginContainer):
    def registerPlugins(self, plugRegistry, usdviewApi):
        self._api = usdviewApi
        self._live = plugRegistry.registerCommandPlugin(
            "DuererLodContainer.live", "Live LOD (follow camera)", _LIVE.toggle, "Toggle camera-driven LOD switching")
        self._once = plugRegistry.registerCommandPlugin(
            "DuererLodContainer.once", "Apply LOD at current camera", _LIVE.once, "Evaluate the UsdLod heuristics once")
        self._clear = plugRegistry.registerCommandPlugin(
            "DuererLodContainer.clear", "Clear LOD overrides", _LIVE.clear, "Back to the exported static selection")
        self._errors = [
            plugRegistry.registerCommandPlugin("DuererLodContainer.err_%s" % (str(px) if px else "dist"), ("LOD error: %g px" % px) if px else "LOD by authored distances", _LIVE.set_error(px), "LOD selection mode")
            for px in (1.0, 3.0, 8.0, None)
        ]
        self._budgets = [
            plugRegistry.registerCommandPlugin("DuererLodContainer.budget_%d" % n, "Chunk budget: %d tiles (%d chunks)" % (n, n * 64), _LIVE.set_budget(n), "Tiles of 8x8 chunks kept loaded around the camera")
            for n in (8, 24, 64, 160)
        ]
        self._presets = [
            plugRegistry.registerCommandPlugin("DuererLodContainer.cycles_" + n, "Cycles: %s (%d samples)" % (n, p["cycles:samples"]), _apply_preset(n), "Set Cycles render settings")
            for n, p in _PRESETS.items()
        ]

    def configureView(self, plugRegistry, plugUIBuilder):
        menu = plugUIBuilder.findOrCreateMenu("Dürer LOD")
        menu.addItem(self._live)
        menu.addItem(self._once)
        menu.addSeparator()
        menu.addItem(self._clear)
        menu.addSeparator()
        for e in self._errors:
            menu.addItem(e)
        menu.addSeparator()
        for b in self._budgets:
            menu.addItem(b)
        menu.addSeparator()
        for p in self._presets:
            menu.addItem(p)
        if os.environ.get("DUERER_LIVE_LOD") == "1":
            # started by tools/usdview_lod.sh: switch Live LOD on once the window is up
            from pxr.Usdviewq.qt import QtCore

            api = self._api
            QtCore.QTimer.singleShot(1000, lambda: _LIVE.timer is None and _LIVE.toggle(api))
        import sys
        sys.stderr.write("Duerer LOD plugin: menu 'Dürer LOD' ready\n")


Tf.Type.Define(DuererLodContainer)
