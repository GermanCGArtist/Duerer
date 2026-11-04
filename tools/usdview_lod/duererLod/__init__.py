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

    def _ensure(self, api):
        import duerer_lod

        if self.switcher is None or self.stage is not api.stage:
            self.stage = api.stage
            self.switcher = duerer_lod.LodSwitcher(api.stage)
            self.last = None
        return self.switcher

    def _camera_pos(self, api):
        cam = api.currentGfCamera
        if cam is None:
            return None
        p = cam.frustum.GetPosition()
        return (p[0], p[1], p[2])

    def tick(self, api, force=False):
        sw = self._ensure(api)
        pos = self._camera_pos(api)
        if pos is None:
            return
        if not force and self.last is not None and sum((a - b) ** 2 for a, b in zip(pos, self.last)) < 1.0:
            return  # camera moved less than a block
        self.last = pos
        n = sw.update(pos, api.stage.GetSessionLayer())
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

    def clear(self, api):
        if self.timer is not None:
            self.toggle(api)
        sw = self._ensure(api)
        sw.clear(api.stage.GetSessionLayer())
        _status(api, "Duerer LOD: session overrides cleared (static selection active)")


_LIVE = _Live()


class DuererLodContainer(PluginContainer):
    def registerPlugins(self, plugRegistry, usdviewApi):
        self._live = plugRegistry.registerCommandPlugin(
            "DuererLodContainer.live", "Live LOD (follow camera)", _LIVE.toggle, "Toggle camera-driven LOD switching")
        self._once = plugRegistry.registerCommandPlugin(
            "DuererLodContainer.once", "Apply LOD at current camera", _LIVE.once, "Evaluate the UsdLod heuristics once")
        self._clear = plugRegistry.registerCommandPlugin(
            "DuererLodContainer.clear", "Clear LOD overrides", _LIVE.clear, "Back to the exported static selection")

    def configureView(self, plugRegistry, plugUIBuilder):
        menu = plugUIBuilder.findOrCreateMenu("Dürer LOD")
        menu.addItem(self._live)
        menu.addItem(self._once)
        menu.addSeparator()
        menu.addItem(self._clear)
        import sys
        sys.stderr.write("Duerer LOD plugin: menu 'Dürer LOD' ready\n")


Tf.Type.Define(DuererLodContainer)
