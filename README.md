# Dürer v0.6.0

<img src="viewer/assets/icon.png" width="112" alt="Dürer logo">

Fast, multithreaded Rust (Edition 2024) CLI and library that exports Minecraft Java worlds (1.18+,
audited for 26.3) and `.litematic` schematics to OpenUSD (binary USDC chunk layers, USDA top-level layers,
MaterialX, Cycles) and GPU-ready caches for **`viewer`**, a cross-platform real-time `wgpu 24` + `egui 0.31`
rasterised PBR & Gaussian-splat viewer (Windows / macOS / Linux).

## Build

Requires Rust ≥ 1.96 (openusd's MSRV; tested with cargo 1.99.1).

```bash
cargo build --release --workspace   # duerer (exporter) + viewer; plain `cargo build` builds only the exporter
cargo test --release --workspace    # 76 workspace tests (74 duerer + 2 viewer); real-world tests skip if the example world / client jar are absent
python scripts/package_release.py --verify   # builds dist/Duerer-<platform>-<arch>.zip + .sha256 with bundled licenses, tools & smoke check
```

Windows builds use static CRT (`+crt-static` in `.cargo/config.toml`) so `duerer.exe` and `viewer.exe` ship
without external VC++ Redistributable DLL dependencies. Code style: `cargo fmt --all` (`rustfmt.toml`, wide lines)
and `cargo clippy --workspace --all-targets -- -D warnings` are clean.

## Usage

```bash
duerer info <world-dir|schematic.litematic> [--json]
duerer export <world-dir|schematic.litematic> --out <out-dir> [--resourcepack <pack>]... [--region=x1,z1,x2,z2]
              [--dimension overworld|the_nether|the_end|ns:id] [--threads N]
              [--client-jar <jar>] [--no-textures] [--no-cave-cull] [--no-wall-seeds]
              [--open-edges] [--water-opacity F] [--format usdc|usda] [--no-greedy] [--no-biome-tint] [--biome-blend R] [--tint-step S] [--light-strength K] [--no-emission]
              [--lod] [--lod-center=x,z] [--lod-distances d1,d2,d3] [--lod-splats] [--texture-scale N]
              [--no-pbr] [--pbr-emission K] [--no-materialx] [--usd-lights] [--incremental] [--json]
              [--viewer-cache] [--cache-only]
duerer export-litematic <schematic.litematic> --out <out-dir> [same options]
```

* `--viewer-cache` also writes `<out>/viewer_cache/` for the real-time viewer (implies `--lod`);
  `--cache-only` writes only the cache (plus `textures/`), no USD layers.

* `--region` is a **block** box (inclusive) in x/z. Use `=` for negative values:
  `--region=-256,-160,-193,-97`. Without it, the whole dimension is exported (mind disk space,
  roughly 70 MB of USDC per dense region).
* Textures and block models come from the resource packs (first wins) and the vanilla client jar,
  auto-detected across **ModsUndBots**, Official Minecraft, Modrinth, and PrismLauncher on Windows,
  macOS, and Linux (`duerer info` shows the detected jar). If none is found, Dürer prints a clear
  `WARNING: NO ASSETS AVAILABLE … FLAT COLOURS` and exports one-colour cubes.
* **Incremental exports (`--incremental`, since v0.6.0):** saves `<out>/duerer_incremental.json` with
  per-chunk `(LastUpdate, InhabitedTime, data_hash)` and options fingerprint, skipping unchanged chunks
  and clean LOD tiles while refreshing root/region manifests.
* **Direct `.litematic` export (since v0.6.0):** pass a `.litematic` file to `duerer export` (auto-detected)
  or `duerer export-litematic` to export Litematica schematics through the full USD/MaterialX/LOD/splat/viewer pipeline.
* **Closed edges (default since v0.1.1):** a `--region` export is capped with side walls that
  show the real cross-section (stone, ores, caves, water), plus a floor under bedrock. Caves cut
  by the walls are kept; sealed caves are still removed. `--open-edges` restores the open
  cut of v0.1.0, which has fewer faces but you can see into the terrain from the side.
* `--water-opacity` (default 0.85): Blender 5.x imports UsdPreviewSurface `opacity` as
  Transmission = 1 − opacity. Lower values make water *darker* in Cycles (refracted sunlight
  doesn't reach the seabed without caustics). usdview/Storm and Karma treat opacity as alpha.
* `--format usdc` (default since v0.1.2): chunk layers are binary crate files, about 2.8× smaller
  than USDA and 4.6× faster to open with pxr. Written with the pure-Rust `openusd` crate (0.8),
  crate version 0.12.0, which reads fine in usd-core 26.08 and Blender 5.3. Since v0.1.7 the chunk
  layers are authored directly as SdfData (no USDA text in between) and encoded in memory. `--format usda`
  writes text chunk layers (handy for diffing and debugging). Root, region and material layers
  stay USDA in both modes, since they are tiny and nice to read.
* **Greedy meshing (default since v0.1.3):** adjacent coplanar full block faces with the same
  material and UV orientation are merged into rectangles (within a chunk). Textures tile via UVs
  beyond 0..1 (`wrap = repeat`), so each block shows exactly the texels it had before. This gives
  2.4–3.2× fewer faces. Plants, partial faces (slab sides, water sides) and tilted faces stay per
  block. `--no-greedy` writes one quad per block face.
* **Biome tints (since v0.1.4):** grass, foliage, dry foliage (leaf litter) and water take their colour
  from the chunk's biome data, computed like the game (biome JSON + colormaps from the client jar,
  swamp/dark-forest modifiers), blended over `--biome-blend` blocks (default 2 = the game's 5×5) and
  quantised to steps of `--tint-step` (default 8) so the number of materials stays small. Spruce and birch
  leaves, lily pads, redstone dust (by power) and stems (by age) use their fixed colours.
  `--no-biome-tint` uses plains colours everywhere.
* **Block entities (since v0.1.4, expanded in v0.6.0):** chests (normal, trapped, ender, copper; single/double), standing and
  wall signs, ceiling and wall hanging signs (with chains + text), beds, shulker boxes, mob/player heads,
  standing/wall banners, decorated pots, bells, conduits, and lectern/enchanting books are built from the
  game's entity models and entity textures.
* **Sign text and banner patterns (since v0.1.5)** come from the block-entity NBT. Text is drawn in the
  game's bitmap font (ascii, accented, non-Latin European pages, so umlauts and © work), laid out like the
  game (4 lines, centred, dye colour darkened ×0.4, glowing text → emissive). Banners stack every
  pattern layer with its dye colour. Not yet: player skins (Steve is used), hanging signs, decorated pots,
  bells, conduits, lectern/enchanting books, unifont-only characters (CJK).
* **Emissive block lights (since v0.1.6):** light-emitting blocks (torches, lanterns, glowstone, sea
  lanterns, froglights, lit furnaces/lamps/campfires/candles/copper bulbs, lava, …) get emissive materials
  with the vanilla light level. Only the glowing part of a texture emits: full-bright blocks emit everywhere,
  small sources through a brightness mask (torch flame, lantern window), and blocks with a dedicated glow
  texture only through it (jack o'lantern face, furnace front). Strength = `--light-strength` (default 4)
  × level/15, with a boost of up to 30× for small glowing areas. Implemented with UsdUVTexture `scale` on
  an `_emit.png` texture; Blender 5.3 turns that into a multiply node. Night scenes: `blender_render.py …
  night=0.03 exposure=1.5`.
* **LODs (`--lod`, UsdLod since v0.1.9):** each chunk prim holds an LOD root `Lod` (UsdLod `LODRootAPI`)
  whose children `full`, `lod1`, `lod2`, `lod3` are the LOD items (the chunk re-voxelised at 1×, 2×, 4×, 8×),
  plus a `LodDistance` prim (`LODDistanceHeuristic`, domain `imaging`, centre = chunk centre, thresholds =
  `--lod-distances`, default **256, 512, 1024** blocks). This is the OpenUSD 26.x standard for camera-based LOD.
  * **Live switching in usdview** (screen-space since v0.1.11: a chunk switches to a coarser level only when
    its cells project to ≤ N px for the current camera and window, default 3 px; menu *LOD error 1/3/8 px* or
    *authored distances*): Hydra does not evaluate UsdLod yet (OpenUSD 26.08: "Hydra support is
    under development"). `tools/usdview_lod.sh <stage>/world.usda` starts usdview with the Dürer plugin:
    menu **Dürer LOD > Live LOD (follow camera)** evaluates the heuristics for the viewport camera (with
    hysteresis) and switches items in the session layer; files on disk are never touched.
  * **Static selection** (`lod_selection.usda`, a sublayer of `world.usda`): `lod:default:index` + item
    visibility from the distance to `--lod-center`, so Blender (imports visible prims only) and today's
    usdview show one level per chunk without any plugin.
  * **Streaming (v0.1.12, tiles since v0.1.14):** in LOD exports every tile of 8×8 chunks is a USD
    *payload* (one USDC file per tile under `chunks/r.X.Z/`), and an always-loaded
    **overview** holds the coarsest level merged per tile of 8×8 chunks (128×128 blocks). The launcher
    opens the stage with `--unloaded` in Storm and starts Live LOD: the plugin loads the chunks of the tiles
    nearest to the camera (menu *Chunk budget 8/24/64/160 tiles*, default 24 = 1536 chunks) and shows the
    overview everywhere else. Since v0.1.13 chunks are only loaded **while the camera rests** (one tile
    per 250 ms tick, ~0.7 s each); while you move, only cheap visibility swaps happen, so navigation stays
    fluid. Far tiles are hidden, not unloaded (unloading stalls Storm for seconds); tiles are unloaded only
    above 3× the budget. A 4096×4096 export opens in ~1.5 s instead of loading 4.8 M prims.
    `DUERER_STREAM=0 tools/usdview_lod.sh …` loads everything (old behaviour). Without the plugin
    (Blender, usdrecord, plain usdview) all chunks load and the overview stays hidden.
  * **Fixed camera:** `tools/lod_select.py <stage>/world.usda <name> --eye=x,y,z --target=x,y,z` writes a
    camera-specific selection + camera (`view_<name>.usda`) for `usdrecord` or Blender.
* `--texture-scale 8` writes nearest-neighbour upscaled PNGs, so renderers that filter linearly
  stay crisp. Alternatively set Image Texture interpolation to *Closest* in Blender
  (`tools/blender_render.py` does that).

### Resource packs and PBR (v0.5.0)

`--resourcepack <pack.zip|dir>` (repeatable, first = highest priority, the client jar is the fallback) has
worked since v0.1: textures, block models and blockstates of the pack replace the vanilla ones. Since v0.5.0
**LabPBR** maps are used too (the format of most PBR packs and shader packs; tested with *Vanilla Mashup 1.5*
from Modrinth, `~/Library/Application Support/ModrinthApp/profiles/<profile>/resourcepacks/`):

| pack file | channels | becomes |
|---|---|---|
| `<tex>_n.png` | R,G normal X,Y (DirectX, Y down), B AO, A height | `textures/<mat>_n.png`: OpenGL tangent-space normal map (Y flipped, Z rebuilt) |
| `<tex>_s.png` | R smoothness, G F0/metal (≥ 230 = metal), B porosity/SSS, A emission (255 = none) | `textures/<mat>_orm.png`: R occlusion (from `_n` B), G roughness = (1 − smoothness)², B metallic; emission texture from A |

UsdPreviewSurface gets `normal` (UsdUVTexture, raw, scale 2 / bias −1), `roughness`, `metallic`, `occlusion`;
the native Cycles network (`materials_cycles.usda`) gets the same via `cycles_normal_map` (tangent, UV `st`)
and `cycles_separate_color`. Emission from the pack replaces Dürer's bright-pixel guess on light blocks and
makes other blocks glow (`--pbr-emission K`, default 1, 0 = off). PBR maps of the *base* texture layer are
used (tint overlays such as the grass side overlay have none). `--no-pbr` ignores them. Not used: height
(parallax), porosity/subsurface, F0 of non-metals, OptiFine connected textures (CTM).
Since v0.6.0, LabPBR normal + AO and ORM maps are also written to `<out>/viewer_cache/atlas_pbr.bin` for the real-time viewer,
and MaterialX (`materials_mtlx.usda` / `world_mtlx.usda`) is emitted alongside `UsdPreviewSurface` and Cycles unless `--no-materialx` is passed.

### Hybrid LODs: meshes + Gaussian splats (`--lod-splats`, v0.4.0)

Coarse re-voxelisation turns trees into leaf cubes and one-block glass walls into solid slabs. With
`--lod-splats` the coarse levels (lod1–lod3) are split:

* **bulk mesh**: the level re-voxelised from the bulk blocks only (terrain, stone, planks, water …);
* **`DetailSplats`** (`ParticleField3DGaussianSplat`, OpenUSD 26.x) inside the same LOD item, built from the
  *full-detail* quads of the detail blocks: leaves, plants, flowers, glass, panes, bars, fences, walls,
  torches, lanterns – everything non-fluid that is thin, has no full side or uses a cutout/translucent
  material. Quads are merged per cell of the level (2/4/8 blocks; per facing direction at 2) by
  area-weighted moment matching; colour = average texel colour × alpha coverage with the sun of
  `lights.usda` baked in (splats are not lit by renderers), opacity = covered area.
* **since v0.4.2** also the solid blocks the coarse mesh would drop (cells below the fill/wall thresholds:
  thin tree trunks, poles, pillars, single blocks), and splats are enlarged (1.5× flat, 1.2× volumetric,
  opacity lowered to keep the coverage) so neighbours overlap instead of leaving holes.

Full detail (level 0) stays exact meshes. The splats switch with their level, so the usdview plugin, the
static selection and `lod_select.py` work unchanged. **Blender 5.3** imports DetailSplats as Gaussian-splat
point clouds and renders them in EEVEE and Cycles; `tools/lod_level_flat.py <world.usda> <level> <out.usdc>`
writes a flattened stage with one level visible everywhere for that. Since v0.4.3 also with
`--viewer-cache` / `--cache-only`: the viewer draws the splats (see Viewer). Test area 256×256
(glass towers, trees): level 1/2/3 = 94k/23k/4.9k bulk quads + 136k/18k/5.6k splats (mesh-only levels:
111k/27k/6.4k quads).

## Output

```
<out>/world.usda          root stage (open this), Y-up, metersPerUnit = 1
<out>/world_cycles.usda   world.usda + sun/sky + native Cycles materials (for the Cycles Hydra delegate)
<out>/world_mtlx.usda     world.usda + sun/sky + MaterialX (ND_standard_surface) materials
<out>/materials.usda      one UsdPreviewSurface material per texture stack
<out>/materials_mtlx.usda MaterialX material library (skipped with --no-materialx)
<out>/lights.usda         sun/sky DomeLight + DistantLight (plus UsdLuxSphereLight prims with --usd-lights)
<out>/duerer_incremental.json  (--incremental) chunk/tile fingerprint cache for skipping clean chunks
<out>/regions/r.X.Z.usda  the chunks of one region (references), or with --lod one payload prim per tile
                          plus the static LOD choice of its chunks
<out>/chunks/c.X.Z.usdc   one layer per chunk (.usda with --format usda): /World/Chunks/c_X_Z, one Mesh per material
<out>/chunks/r.X.Z/t.X.Z.usdc  (--lod) one layer per 8x8-chunk tile: /Tile/c_X_Z (always USDC)
<out>/overview/r.X.Z.usdc (--lod) coarsest level merged per 8x8-chunk tile
<out>/textures/*.png      textures, tint baked in, overlays composited, animated → frame 0
<out>/export_stats.json   counts, timings, peak memory, skipped blocks, missing textures
<out>/viewer_cache/       (--viewer-cache / --cache-only) GPU-ready cache for `viewer`
```

**Coordinates:** 1 unit = 1 block = 1 m, raw Minecraft world coordinates (X east, Y up, Z south).
The stage says `upAxis = "Y"`. Blender's USD importer converts it to Z-up, so Minecraft
(x, y, z) appears in Blender at (x, −z, y), with north pointing to Blender +Y.

**Layers (without `--lod`):** every layer defines the same root prim `/World`. The root stage and region
layers *reference* the next level down. Material bindings use absolute paths `</World/Materials/…>` that
stay valid through the references.

**Layers with `--lod` (v0.1.14):** `world.usda` references each region at its own prim
`/World/Regions/r_X_Z`; its tiles become `/World/Regions/r_X_Z/t_X_Z`, each with a payload to its tile
layer (chunks: `…/t_X_Z/c_X_Z`) and each overview layer at `/World/Overview/r_X_Z` (authored invisible). USD drops relationship
targets outside a payload/reference, so chunk and overview meshes *inherit* the class
`/World/Materials/_bind_<mat>` (in materials.usda), which holds `material:binding = </World/Materials/<mat>>`;
all meshes share the same materials (v0.1.13; v0.1.12 used per-chunk material copies). One prim per region
instead of all arcs on `/World` makes loading chunks ~50× faster.

## Viewer

```bash
duerer export <world> --out <out> --cache-only [--region=…]      # or --viewer-cache next to the USD export
cargo run --release -p viewer -- <out>                            # <out> or <out>/viewer_cache
```

Controls (Minecraft creative flight, since v0.2.1; `egui` HUD/Inspector since v0.6.0): the mouse is captured at start (click into the window to
capture it again), **mouse** look, **WASD** move horizontally, **Space** up, **Shift** down, **Ctrl** or
**double-tap W** sprint (×2, wider FOV), **mouse wheel** fly speed (default 10.9 blocks/s like Minecraft),
**F1** hide the HUD, **Tab** toggle the `egui` Inspector panel (live telemetry, sun/exposure/LOD sliders, feature toggles, camera copy),
**F2** screenshot to `<cache>/screenshots/`, **F3** tint by LOD level, **F4** shadows on/off,
**F6** ambient occlusion on/off, **F7** bloom on/off, **F8** LabPBR shading on/off, **[ / ]** sun lower / higher, **Shift+[ / ]** turn the sun,
**V** vsync on/off,
**P** print the camera as `--pos/--look`, **Esc** release mouse (again: quit; Cmd+Q also quits). The window title shows frame time
(p50/p99), GPU time of the frame, draw calls (view and shadows), nodes fading between levels, triangles, resident MB and pending loads; the graph in the
bottom-left corner shows the last 240 frame times (lines at 16.7 and 33.3 ms), the white bar pending loads,
the blue bar GPU memory use against the budget.

Options: `--px N` LOD threshold (a level is refined while one of its cells covers more than N pixels; default 4,
±20 % hysteresis), `--mem-mb` GPU memory budget for node buffers (default 8192, LRU eviction),
`--threads` loader threads (6), `--upload-mb` per-frame insert budget (64), `--size WxH` window (logical px),
`--fov`, `--vsync off`, `--pos x,y,z --look yaw,pitch` (degrees; yaw 0 looks north = −Z, pitch > 0 looks up — press
**P** in the viewer to print the current values), `--screenshot out.png [--after s]` (save one frame and exit),
`--bench low|high|turn|horizon|all [--bench-out f.json]` (scripted flight, no vsync, prints frame/GPU/CPU percentiles),
`--fade S` LOD cross-fade duration (0.35 s, 0 = hard switch), `--exposure X` (0.72), `--sun elevation,azimuth`
(48,35 degrees), `--no-fx` or `--fx shadows,ao,bloom` (which effects start on), `--no-pbr` (disable LabPBR shading), `--version`.

**Cache layout** (`viewer_cache/`, details in `src/vcache.rs`): `manifest.json` (levels, files, materials, one
row per node), `tiles/r.X.Z.bin` (all tiles of a region at levels 0–3), `coarse.bin` (levels 4–8),
`atlas.bin` (texture atlas). A node is one LZ4 block of 20-byte vertices (quantised u16 position + material
id, snorm normal, f32 uv), opaque/cutout quads first, then translucent/water quads → one draw call per node and
pass. Levels: 0–3 = full, lod1–3 per 128-block tile (exactly the USD LOD meshes); 4–8 = coarse nodes of
256…4096 blocks, always 16×16 cells of 16…256 blocks, built by re-voxelising the level below (lod3 cells →
16 → 32 … with the lod.rs rules), greedy-meshed. Textures: one 16 px tile per material in 1024 px pages of a
2D texture array (Metal allows only 2048 layers, worlds have > 6 000 materials), 5 mip levels built per tile,
plus emission pages; the shader repeats per block with `fract(uv)` and picks the mip level from the UV
derivatives (nearest texel, no bleeding between tiles).

**Renderer:** quadtree from the coarsest level down, frustum culling per node, screen-space LOD with
hysteresis; a node is only refined once all its children are resident (else it is drawn and the children are
requested by priority = projected cell size), so there are never holes or overlaps. Loader threads read +
decompress + create the GPU buffer (wgpu devices are thread-safe), the render thread only swaps them in.
Reverse-Z infinite projection, camera-relative positions, back-face culling for opaque geometry.

Frame (since v0.3.0, `viewer/src/render.rs`, shaders `common.wgsl` / `shader.wgsl` / `post.wgsl` / `shadow.wgsl`):
1. **Sun shadows:** 4 cascades (24 / 80 / 280 / 1000 blocks, 2048² each), texel-snapped so they do not shimmer,
   3×3 PCF, normal-offset bias, blended over the last 20 % of each cascade (no visible resolution line).
   The world is static, so a cascade is only re-rendered when its box has drifted (nearest two every frame
   they drift, one far cascade every 2nd frame) or when a caster it waited for has loaded. Casters inside the
   view are exactly the view's tiles, cross-fade included (dithered in the shadow map, blended by PCF), so a
   shadow changes detail together with its object and never drops below what is visible; casters outside the
   view use their own hysteresis and are streamed in like visible tiles (lower priority).
2. **G-buffer** (deferred): albedo, normal, emission + depth. The pass only fetches and alpha-tests.
3. **SSAO** at half resolution (8 samples, normals from depth snapped to the block axes) + depth-aware blur.
4. **Composite:** sun × shadow + sky/ground ambient × AO + emission, physically-inspired sky with sun disk,
   squared-exponential fog towards the sky colour.
5. **Transparency:** weighted blended order-independent transparency (glass, ice, water: any number of layers
   without sorting artefacts); glass back faces culled like in Minecraft, water both sides with animated waves,
   Fresnel sky reflection and sun glint.
6. **Bloom** (6-level down/up chain) and **ACES tone mapping** with dithering.
7. **LOD cross-fade:** when a level replaces another, both are drawn for 0.35 s with complementary dither
   masks, so every pixel shows exactly one of them and the switch blends instead of popping.
8. **Gaussian splats** (caches built with `--lod-splats`): the detail blocks of levels 1–8 are splats
   instead of re-voxelised cubes. Levels 1–3 store `splat::build`'s Gaussians per tile; levels 4–8 merge the
   level-3 Gaussians per coarse cell by moment matching (mean, covariance, opacity = covered area) and keep
   up to 8 per cell, merging only while the result stays opaque (scattered trees stay separate). The cache
   stores unlit albedo + the share of the area facing each axis direction, so the viewer lights splats like
   the meshes (sun × shadow map + sky/ground ambient + fog, sun direction adjustable). Drawn as EWA ellipses
   (3D covariance projected with the Jacobian of the projection, 3σ quads) in the OIT pass, depth-tested
   against the opaque pass, cross-faded with their level, and alpha-tested into the shadow maps so distant
   trees keep their shadows. Without `--lod-splats` the cache is unchanged.

## Tools

* `tools/run_test.py` (cross-platform) / `tools/run_test.sh`: writes `export/<version>_<YYYYMMDD-HHMM>_<desc>/`
  with `run.log`, verification, and optional Blender renders.
* `tools/usdview_lod.py` / `tools/usdview_lod.sh`: cross-platform `usdview` launcher with the `duererLod` plugin
  and Blender OCIO auto-detection.
* `tools/verify_usd.py <world.usda> [x1 z1 x2 z2]`: usdchecker checks (UsdValidation),
  prim/mesh/material counts and composed bbox vs. the requested block box (see `tools/requirements.txt`).
* `tools/compare_stages.py <a/world.usda> <b/world.usda>`: value-by-value comparison of two
  composed stages (prims, types, all attribute values, relationship targets).
* `tools/compare_area.py <a/world.usda> <b/world.usda>`: total surface area per (material,
  face direction). Greedy and non-greedy exports of the same area must match exactly.
* `tools/blender_render.py`: headless Blender 5.x import plus Cycles renders (auto-detects Blender on Windows,
  macOS, and Linux).
* `scripts/package_release.py`: packages `duerer`, `viewer`, runtime dependencies, `tools/`, and
  `ThirdParty/THIRD_PARTY_LICENSES.txt` into `dist/Duerer-<platform>-<arch>.zip` with SHA-256 verification.

## What is exported

* All blocks with JSON models: full blocks, stairs, slabs, fences, walls, panes, plants (cross),
  torches, rails and so on. This covers blockstate variants and multipart, element rotation and rescale,
  variant x/y rotation, `uvlock: true` UV counter-rotation, deterministic position-seeded random variants,
  UV rotation and biome/colormap tints.
* Water and lava as separate fluid meshes and materials (top surface at 14/16, flat).
  Waterlogged blocks, kelp and seagrass also get water.
* Culling: faces hidden by a full opaque neighbour side (also across chunk and region borders);
  glass, ice, slime and honey hide faces against themselves; faces not reachable from the sky
  (sealed caves) are removed by a flood fill.

Not yet: player skins (Steve is used), unifont-only CJK glyphs, animated textures (cropped to frame 0), mobs, USD point instancing.
These are marked as `TODO(...)` in the code.
