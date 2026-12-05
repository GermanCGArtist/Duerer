"""Headless Blender check: import a Duerer stage and render thumbnails.

Can be run either inside Blender:
    blender -b --factory-startup -P blender_render.py -- <world.usda> <out_dir> [samples] [res_x]
Or directly with Python (auto-detects Blender 5.x on Windows, macOS, and Linux):
    python blender_render.py <world.usda> <out_dir> [samples] [res_x]

Writes <out_dir>/render_oblique.png, render_top.png and blender_report.json.
"""
import glob
import json
import math
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path


def find_blender() -> str | None:
    """Locate Blender 5.x (or fallback Blender executable) across Windows, macOS, and Linux."""
    for env_var in ("DUERER_BLENDER", "BLENDER_BIN"):
        val = os.environ.get(env_var)
        if val and Path(val).is_file():
            return val

    candidates: list[str] = []
    if sys.platform == "win32":
        prog_files = [
            os.environ.get("ProgramFiles", r"C:\Program Files"),
            os.environ.get("ProgramFiles(x86)", r"C:\Program Files (x86)"),
        ]
        for pf in prog_files:
            candidates.extend(sorted(glob.glob(os.path.join(pf, "Blender Foundation", "Blender 5.*", "blender.exe")), reverse=True))
            candidates.extend(sorted(glob.glob(os.path.join(pf, "Blender Foundation", "Blender*", "blender.exe")), reverse=True))
    elif sys.platform == "darwin":
        candidates.append("/Applications/Blender 5.app/Contents/MacOS/Blender")
        candidates.extend(sorted(glob.glob("/Applications/Blender 5*.app/Contents/MacOS/Blender"), reverse=True))
        candidates.append("/Applications/Blender.app/Contents/MacOS/Blender")
        candidates.extend(sorted(glob.glob("/Applications/Blender*.app/Contents/MacOS/Blender"), reverse=True))
    else:
        candidates.extend(sorted(glob.glob("/opt/blender*5*/blender"), reverse=True))
        candidates.extend(sorted(glob.glob("/opt/blender*/blender"), reverse=True))
        candidates.extend(["/usr/local/bin/blender", "/usr/bin/blender"])
        home = Path.home()
        candidates.extend(sorted(glob.glob(str(home / "blender*5*" / "blender")), reverse=True))
        candidates.extend(sorted(glob.glob(str(home / "blender*" / "blender")), reverse=True))

    which = shutil.which("blender")
    if which:
        candidates.append(which)

    for c in candidates:
        if c and Path(c).is_file():
            return c
    return None


def _reexec_in_blender() -> None:
    blender = find_blender()
    if not blender:
        sys.stderr.write(
            "Error: Blender 5.x executable not found. Set DUERER_BLENDER or install Blender 5.\n"
        )
        sys.exit(1)
    args = sys.argv[1:]
    if "--" in args:
        args = args[args.index("--") + 1 :]
    cmd = [blender, "-b", "--factory-startup", "-P", str(Path(__file__).resolve()), "--", *args]
    raise SystemExit(subprocess.call(cmd))


try:
    import bpy  # type: ignore
    from mathutils import Vector  # type: ignore
except ImportError:
    if __name__ == "__main__":
        _reexec_in_blender()
    bpy = None  # type: ignore
    Vector = None  # type: ignore


def _configure_cycles_gpu(scene, report: dict) -> None:
    try:
        prefs = bpy.context.preferences.addons["cycles"].preferences
        if sys.platform == "darwin":
            backends = ["METAL"]
        else:
            backends = ["OPTIX", "CUDA", "HIP", "ONEAPI"]
        for backend in backends:
            try:
                prefs.compute_device_type = backend
                prefs.get_devices()
                devices = [d for d in prefs.devices if d.type != "CPU"]
                if devices:
                    for d in prefs.devices:
                        d.use = True
                    scene.cycles.device = "GPU"
                    report["gpu_backend"] = backend
                    return
            except Exception:
                continue
        scene.cycles.device = "CPU"
        report["gpu_backend"] = "CPU"
    except Exception as e:
        report["gpu_error"] = str(e)


def run_blender_render() -> None:
    argv = sys.argv[sys.argv.index("--") + 1 :]
    stage, out_dir = argv[0], argv[1]
    os.makedirs(out_dir, exist_ok=True)
    samples = int(argv[2]) if len(argv) > 2 else 32
    res_x = int(argv[3]) if len(argv) > 3 else 1280
    # Optional close-up: cam=x,y,z target=x,y,z [lens=mm] [name=file] in Minecraft coordinates.
    opts = dict(a.split("=", 1) for a in argv[4:] if "=" in a)

    bpy.ops.wm.read_factory_settings(use_empty=True)
    _t = time.time()
    bpy.ops.wm.usd_import(filepath=stage)
    import_seconds = time.time() - _t

    meshes = [o for o in bpy.data.objects if o.type == "MESH"]
    # Minecraft textures are 16x16 pixel art: use nearest filtering.
    closest = 0
    for m in bpy.data.materials:
        if m.node_tree:
            for n in m.node_tree.nodes:
                if n.type == "TEX_IMAGE":
                    n.interpolation = "Closest"
                    closest += 1

    bpy.context.evaluated_depsgraph_get()
    lo = Vector((1e9, 1e9, 1e9))
    hi = Vector((-1e9, -1e9, -1e9))
    polys = 0
    for o in meshes:
        polys += len(o.data.polygons)
        for c in o.bound_box:
            w = o.matrix_world @ Vector(c)
            lo = Vector(map(min, lo, w))
            hi = Vector(map(max, hi, w))
    center = (lo + hi) / 2
    size = hi - lo
    report = {
        "import_seconds": round(import_seconds, 2),
        "objects": len(bpy.data.objects),
        "meshes": len(meshes),
        "materials": len(bpy.data.materials),
        "images": len(bpy.data.images),
        "polygons": polys,
        "closest_nodes": closest,
        "bbox_min_blender": list(lo),
        "bbox_max_blender": list(hi),
        "size_blender": list(size),
        "missing_images": [i.filepath for i in bpy.data.images if not i.has_data and not i.packed_file and i.size[0] == 0],
    }

    scene = bpy.context.scene
    scene.render.engine = "CYCLES"
    scene.cycles.samples = samples
    scene.cycles.use_denoising = True
    scene.cycles.transparent_max_bounces = 64  # deep glass/leaf stacks
    _configure_cycles_gpu(scene, report)
    scene.render.resolution_x = res_x
    scene.render.resolution_y = int(res_x * 9 / 16)
    scene.view_settings.view_transform = "Standard"

    world = bpy.data.worlds.new("Sky")
    scene.world = world
    world.use_nodes = True
    bg = world.node_tree.nodes["Background"]
    bg.inputs[0].default_value = (0.55, 0.7, 0.95, 1)
    bg.inputs[1].default_value = 0.8

    sun_data = bpy.data.lights.new("Sun", "SUN")
    sun_data.energy = 3.5
    sun_data.angle = math.radians(3)
    sun = bpy.data.objects.new("Sun", sun_data)
    scene.collection.objects.link(sun)
    sun.rotation_euler = (math.radians(50), math.radians(10), math.radians(35))
    if "night" in opts:  # night=<moon strength>: dark sky, dim bluish moon, lit only by emissive blocks
        bg.inputs[0].default_value = (0.02, 0.03, 0.06, 1)
        bg.inputs[1].default_value = 0.3
        sun_data.energy = float(opts["night"])
        sun_data.color = (0.7, 0.8, 1.0)
    if "exposure" in opts:
        scene.view_settings.exposure = float(opts["exposure"])

    cam_data = bpy.data.cameras.new("Cam")
    cam_data.clip_end = 10000
    cam = bpy.data.objects.new("Cam", cam_data)
    scene.collection.objects.link(cam)
    scene.camera = cam

    def look_at(obj, target):
        d = target - obj.location
        obj.rotation_euler = d.to_track_quat("-Z", "Y").to_euler()

    def mc(v):
        x, y, z = (float(c) for c in v.split(","))
        return Vector((x, -z, y))  # Minecraft (Y-up) -> Blender (Z-up) as the USD importer maps it

    if "cam" in opts:
        cam_data.lens = float(opts.get("lens", 35))
        cam.location = mc(opts["cam"])
        look_at(cam, mc(opts["target"]))
        if "lamp" in opts:  # point light at the camera, for enclosed interiors (no block lights yet)
            ld = bpy.data.lights.new("Lamp", "POINT")
            ld.energy = float(opts["lamp"])
            ld.shadow_soft_size = 0.2
            lo_obj = bpy.data.objects.new("Lamp", ld)
            scene.collection.objects.link(lo_obj)
            lo_obj.location = cam.location
        name = opts.get("name", "render_closeup")
        scene.render.filepath = os.path.join(out_dir, f"{name}.png")
        bpy.ops.render.render(write_still=True)
        with open(os.path.join(out_dir, f"blender_report_{opts.get('name', 'closeup')}.json"), "w", encoding="utf-8") as f:
            json.dump(report, f, indent=2)
        print("BLENDER_REPORT", json.dumps(report))
        sys.exit(0)

    horiz = max(size.x, size.y)
    # Oblique view from the south-east (Minecraft +X +Z = Blender +X -Y), 35 degrees down.
    cam_data.type = "PERSP"
    cam_data.lens = 35
    dist = horiz * 1.25 + 10
    ground = Vector((center.x, center.y, hi.z - min(size.z, horiz) * 0.5))
    cam.location = ground + Vector((dist * 0.6, -dist * 0.6, dist * 0.7))
    look_at(cam, ground)
    scene.render.filepath = os.path.join(out_dir, "render_oblique.png")
    bpy.ops.render.render(write_still=True)

    # Top-down orthographic view, north up (Minecraft -Z = Blender +Y).
    cam_data.type = "ORTHO"
    cam_data.ortho_scale = horiz * 1.05
    cam.location = Vector((center.x, center.y, hi.z + 50))
    cam.rotation_euler = (0, 0, 0)
    scene.render.resolution_y = res_x
    scene.render.filepath = os.path.join(out_dir, "render_top.png")
    bpy.ops.render.render(write_still=True)

    with open(os.path.join(out_dir, "blender_report.json"), "w", encoding="utf-8") as f:
        json.dump(report, f, indent=2)
    print("BLENDER_REPORT", json.dumps(report))


if __name__ == "__main__" and bpy is not None:
    run_blender_render()
