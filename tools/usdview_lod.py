#!/usr/bin/env python3
"""Cross-platform launcher for usdview with the Duerer live-LOD plugin and OCIO auto-detection.

Usage:
    python tools/usdview_lod.py <export>/stage/world.usda [usdview options]

Environment overrides:
    DUERER_USD      Path to OpenUSD installation root
    DUERER_STREAM   "1" (default) opens unloaded with Live LOD; "0" loads all payloads
    CYCLES_DEVICE   Cycles Hydra device (defaults to METAL on macOS, CUDA on Windows/Linux)
    OCIO            Path to OpenColorIO config.ocio (auto-detected from Blender if unset)
"""
from __future__ import annotations

import glob
import os
import shutil
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent


def _find_ocio() -> str | None:
    patterns: list[str] = []
    if sys.platform == "win32":
        for pf in (
            os.environ.get("ProgramFiles", r"C:\Program Files"),
            os.environ.get("ProgramFiles(x86)", r"C:\Program Files (x86)"),
        ):
            patterns.append(os.path.join(pf, "Blender Foundation", "Blender*", "*", "datafiles", "colormanagement", "config.ocio"))
    elif sys.platform == "darwin":
        patterns.append("/Applications/Blender*.app/Contents/Resources/*/datafiles/colormanagement/config.ocio")
    else:
        patterns.extend([
            "/usr/share/blender/*/datafiles/colormanagement/config.ocio",
            "/opt/blender*/*/datafiles/colormanagement/config.ocio",
            str(Path.home() / "blender*" / "*" / "datafiles" / "colormanagement" / "config.ocio"),
        ])
    for pat in patterns:
        matches = sorted(glob.glob(pat), reverse=True)
        if matches:
            return matches[0]
    return None


def _find_usd_root() -> Path | None:
    env_root = os.environ.get("DUERER_USD")
    if env_root and Path(env_root).is_dir():
        return Path(env_root)
    home = Path.home()
    for cand in (home / "USD-onetbb", home / "USD"):
        if cand.is_dir():
            return cand
    return None


def _find_usdview_cmd(usd_root: Path | None) -> list[str]:
    if usd_root:
        names = ["usdview.exe", "usdview.cmd", "usdview.bat", "usdview"] if sys.platform == "win32" else ["usdview"]
        for name in names:
            p = usd_root / "bin" / name
            if p.is_file():
                if sys.platform == "win32" and p.suffix == "":
                    return [sys.executable, str(p)]
                return [str(p)]
    which = shutil.which("usdview")
    if which:
        return [which]
    return [sys.executable, "-m", "pxr.Usdviewq"]


def main() -> int:
    env = os.environ.copy()
    usd_root = _find_usd_root()
    plugin_dir = HERE / "usdview_lod"

    py_paths = [str(plugin_dir)]
    if usd_root:
        for cand in sorted(
            glob.glob(str(usd_root / "lib" / "python*" / "site-packages"))
            + [str(usd_root / "lib" / "python")]
        ):
            if Path(cand).is_dir():
                py_paths.append(cand)
                break
    if env.get("PYTHONPATH"):
        py_paths.append(env["PYTHONPATH"])
    env["PYTHONPATH"] = os.pathsep.join(py_paths)

    plug_paths = [str(plugin_dir)]
    cycles_plug = Path.home() / "cycles-src" / "install-onetbb" / "hydra" / "plugInfo.json"
    if usd_root == Path.home() / "USD-onetbb" and cycles_plug.is_file():
        plug_paths.append(str(cycles_plug.parent))
    if env.get("PXR_PLUGINPATH_NAME"):
        plug_paths.append(env["PXR_PLUGINPATH_NAME"])
    env["PXR_PLUGINPATH_NAME"] = os.pathsep.join(plug_paths)

    env.setdefault("CYCLES_DEVICE", "METAL" if sys.platform == "darwin" else "CUDA")

    if not env.get("OCIO"):
        ocio = _find_ocio()
        if ocio:
            env["OCIO"] = ocio

    args = list(sys.argv[1:])
    if "cycles" in env["PXR_PLUGINPATH_NAME"].lower():
        for i, a in enumerate(args):
            p = Path(a)
            if p.name == "world.usda":
                cycles_stage = p.with_name("world_cycles.usda")
                if cycles_stage.is_file():
                    args[i] = str(cycles_stage)
                    sys.stderr.write(f"opening {args[i]} (Cycles materials layered over world.usda)\n")

    extra: list[str] = []
    if "--renderer" not in args and "-r" not in args:
        extra.extend(["--renderer", "Storm"])
    if env.get("DUERER_STREAM", "1") == "1":
        extra.append("--unloaded")
        env["DUERER_LIVE_LOD"] = "1"

    cmd = [*_find_usdview_cmd(usd_root), *extra, *args]
    sys.stderr.write(
        f"usdview: {' '.join(cmd)}, plugins: {env['PXR_PLUGINPATH_NAME']}, "
        f"Cycles device: {env['CYCLES_DEVICE']}, OCIO: {env.get('OCIO', 'none')}\n"
    )
    return subprocess.call(cmd, env=env)


if __name__ == "__main__":
    raise SystemExit(main())
