# Dürer v0.1.1

Fast, multithreaded CLI that exports Minecraft Java worlds (1.18+, tested with 26.1.2 /
DataVersion 4790) to OpenUSD (USDA) for Blender (Cycles).

## Build

Requires Rust (tested with cargo 1.99.1).

```bash
cd Versions/v0.1.1
cargo build --release
cp target/release/duerer bin/
cargo test --release          # 25 tests; real-world tests skip if the example world / client jar are absent
```

`bin/duerer` is the built binary of this version (macOS arm64). You can delete `target/` to
save space; it is only the build cache.

## Usage

```bash
duerer info <world-dir>
duerer export <world-dir> --out <out-dir> [--resourcepack <pack>]... [--region=x1,z1,x2,z2]
              [--dimension overworld|the_nether|the_end|ns:id] [--threads N]
              [--client-jar <jar>] [--no-textures] [--no-cave-cull] [--no-wall-seeds]
              [--open-edges] [--water-opacity F] [--texture-scale N]
```

* `--region` is a **block** box (inclusive) in x/z. Use `=` for negative values:
  `--region=-256,-160,-193,-97`. Without it, the whole dimension is exported (mind disk space,
  roughly 250 MB of USDA per region).
* Textures and block models come from the resource packs (first wins) and the vanilla client jar,
  auto-detected from the world version (`~/Library/Application Support/minecraft/versions/<v>/<v>.jar`,
  `~/.minecraft`, `%APPDATA%/.minecraft`). If none is found, Dürer prints a clear
  `WARNING: NO ASSETS AVAILABLE … FLAT COLOURS` and exports one-colour cubes.
* **Closed edges (default since v0.1.1):** a `--region` export is capped with side walls that
  show the real cross-section (stone, ores, caves, water), plus a floor under bedrock. Caves cut
  by the walls are kept; sealed caves are still removed. `--open-edges` restores the open
  cut of v0.1.0, which has fewer faces but you can see into the terrain from the side.
* `--water-opacity` (default 0.85): Blender 5.x imports UsdPreviewSurface `opacity` as
  Transmission = 1 − opacity. Lower values make water *darker* in Cycles (refracted sunlight
  doesn't reach the seabed without caustics). usdview/Storm and Karma treat opacity as alpha.
* `--texture-scale 8` writes nearest-neighbour upscaled PNGs, so renderers that filter linearly
  stay crisp. Alternatively set Image Texture interpolation to *Closest* in Blender
  (`tools/blender_render.py` does that).

## Output

```
<out>/world.usda          root stage (open this), Y-up, metersPerUnit = 1
<out>/materials.usda      one UsdPreviewSurface material per texture stack
<out>/regions/r.X.Z.usda  references the chunk layers of one region
<out>/chunks/c.X.Z.usda   one layer per chunk: /World/Chunks/c_X_Z, one Mesh per material
<out>/textures/*.png      textures, tint baked in, overlays composited, animated → frame 0
<out>/export_stats.json   counts, timings, peak memory, skipped blocks, missing textures
```

**Coordinates:** 1 unit = 1 block = 1 m, raw Minecraft world coordinates (X east, Y up, Z south).
The stage says `upAxis = "Y"`. Blender's USD importer converts it to Z-up, so Minecraft
(x, y, z) appears in Blender at (x, −z, y), with north pointing to Blender +Y.

**Layers:** every layer defines the same root prim `/World`. The root stage and region layers *reference*
the next level down. Material bindings use absolute paths `</World/Materials/…>` that stay valid
through the references. References were chosen over payloads because they are simpler, and
Blender loads everything anyway. Payloads are a one-line change later.

## Tools

* `tools/run_test.sh <desc> [--render] [--expect x1,z1,x2,z2] -- <export args>`: writes
  `export/<version>_<YYYYMMDD-HHMM>_<desc>/` with `run.log`, `/usr/bin/time -l` output,
  verification and optional Blender renders.
* `tools/verify_usd.py <world.usda> [x1 z1 x2 z2]`: usdchecker checks (UsdValidation),
  prim/mesh/material counts and composed bbox vs. the requested block box. Run with the venv at
  `<project>/.venv-usd` (`pip install usd-core`).
* `tools/blender_render.py`: headless Blender import plus Cycles renders (oblique + top-down):
  `"/Applications/Blender 5.app/Contents/MacOS/Blender" -b --factory-startup -P tools/blender_render.py -- <world.usda> <out-dir> [samples] [res]`

## What is exported

* All blocks with JSON models: full blocks, stairs, slabs, fences, walls, panes, plants (cross),
  torches, rails and so on. This covers blockstate variants and multipart, element rotation and rescale,
  variant x/y rotation, UV rotation and tint (fixed plains colours).
* Water and lava as separate fluid meshes and materials (top surface at 14/16, flat).
  Waterlogged blocks, kelp and seagrass also get water.
* Culling: faces hidden by a full opaque neighbour side (also across chunk and region borders);
  glass, ice, slime and honey hide faces against themselves; faces not reachable from the sky
  (sealed caves) are removed by a flood fill.

Not yet: block entities (chests, signs, beds, banners, heads, …), biome tints, uvlock,
random variants, animated textures, entities, MaterialX, USDC, LOD, instancing, incremental export.
These are marked as `TODO(...)` in the code.
