"""usdview plugin: "Dürer LOD" menu with live, camera-driven LOD switching.

Launch with tools/usdview_lod.sh (sets PXR_PLUGINPATH_NAME and PYTHONPATH), then use
Dürer LOD > Live LOD (follow camera).
"""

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

    def _ensure(self, api):
        import duerer_lod

        if self.switcher is None or self.stage is not api.stage:
            self.stage = api.stage
            self.switcher = duerer_lod.LodSwitcher(api.stage)
            self.last = None
        return self.switcher

    def _camera(self, api):
        """(position, vertical fov in degrees, viewport height in px) or None."""
        from pxr import Gf

        cam = api.currentGfCamera
        if cam is None:
            return None
        p = cam.frustum.GetPosition()
        fov = cam.GetFieldOfView(Gf.Camera.FOVVertical)
        return (p[0], p[1], p[2]), fov, max(1, api.viewportSize[1])

    def tick(self, api, force=False):
        sw = self._ensure(api)
        cam = self._camera(api)
        if cam is None:
            return
        pos, fov, height = cam
        state = (pos, round(fov, 2), height, self.max_px)
        if not force and self.last is not None and self.last[1:] == state[1:] and sum((a - b) ** 2 for a, b in zip(pos, self.last[0])) < 1.0:
            return  # camera moved less than a block, same zoom / window / mode
        self.last = state
        screen = (fov, height, self.max_px) if self.max_px else None
        n = sw.update(pos, api.stage.GetSessionLayer(), screen)
        if n:
            _status(api, "Duerer LOD: %d chunks switched, levels %s" % (n, sw.histogram()))

    def toggle(self, api):
        from pxr.Usdviewq.qt import QtCore

        if self.timer is not None:
            self.timer.stop()
            self.timer = None
            _status(api, "Duerer LOD: live switching OFF")
            return
        self.timer = QtCore.QTimer(api.qMainWindow)
        self.timer.timeout.connect(lambda: self.tick(api))
        self.timer.start(250)
        self.tick(api, force=True)
        _status(api, "Duerer LOD: live switching ON (%d LOD roots)" % len(self.switcher.roots))

    def once(self, api):
        self.tick(api, force=True)

    def set_error(self, px):
        def run(api):
            self.max_px = px
            mode = ("screen space, %g px" % px) if px else "authored distances"
            _status(api, "Duerer LOD: %s" % mode)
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
        for p in self._presets:
            menu.addItem(p)
        import sys
        sys.stderr.write("Duerer LOD plugin: menu 'Dürer LOD' ready\n")


Tf.Type.Define(DuererLodContainer)
