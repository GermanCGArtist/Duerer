# Dürer v0.5.1 – Notes

(Earlier notes carried over; version additions at the end.)

## Example world: `exampleworld/bestes_proejct_02` (read-only)

Findings from inspecting the world on 2026-11-04:

| Item | Value |
|---|---|
| Minecraft version | **26.1.2** (`level.dat` → `Data.Version.Name`), series `main`, not a snapshot |
| DataVersion | **4790** (chunk NBT also carries `DataVersion = 4790`) |
| Server brands | vanilla, Paper, Spigot, fabric (`WasModded = 1`) |
| Spawn | (-240, 65, -144) in `minecraft:overworld` |
| Level name | `world` |

### Layout differs from the classic one

`level.dat` is tiny (487 bytes). Most of the former `level.dat` content now lives in
`data/minecraft/*.dat` (game_rules, world_gen_settings, weather, …). The dimension
data is no longer at `region/`, `DIM-1/`, `DIM1/` but at:

```
dimensions/<namespace>/<id>/region/r.X.Z.mca     # block data (what Dürer reads)
dimensions/<namespace>/<id>/entities/            # mobs – ignored in v0.1
dimensions/<namespace>/<id>/poi/                 # ignored
dimensions/<namespace>/<id>/data/                # per-dimension data (journeymap, paper, …)
```

Dimensions present (all `minecraft:` namespace):

| Dimension | Region files | Region X range | Region Z range | Size |
|---|---|---|---|---|
| overworld | 1345 | -48 … 88 | -46 … 27 | 9.1 GB |
| the_nether | 162 | -35 … 10 | -11 … 6 | 603 MB |
| the_end | 169 | -5 … 20 | -22 … 11 | 266 MB |

Dürer looks for `dimensions/<ns>/<id>/region` first and falls back to the classic
layout (`region/`, `DIM-1/region`, `DIM1/region`) for older worlds.

### Chunk format

* Region files use only compression type **2 (zlib)** (sampled 152 346 chunks in 200 files).
  No external `.mcc` files. Dürer also supports gzip (1), none (3), LZ4 (4) and external
  chunks (bit 128) but those paths are untested against real data.
* Chunk NBT is the 1.18+ flat layout: `xPos`, `zPos`, `yPos = -4`, `Status = "minecraft:full"`,
  `sections[]` with `Y`, `block_states{palette, data}`, `biomes{palette, data}`,
  `block_entities[]` at chunk root.
* Overworld: 24 block sections, Y = -4 … 19 → blocks y = -64 … 319 (384 high).
  Dürer derives the height from the sections instead of hard-coding it.
* Block-state packing: entries never span two longs (1.16+ scheme),
  `bits = max(4, ceil(log2(palette_len)))`, index = `y*256 + z*16 + x`.

### Assets

* The client jar for the exact version is installed:
  `~/Library/Application Support/minecraft/versions/26.1.2/26.1.2.jar`
  (1215 files under `textures/block/`, block models and blockstates). Dürer reads it
  read-only and auto-detects it from the world's version name.
* A resource pack `Vanilla_Mashup` exists in the launcher's `resourcepacks/` – can be
  passed with `--resourcepack`.
* Model JSON format in 26.1.2 is still the classic `blockstates/*.json` (variants / multipart)
  + `models/block/*.json` (parent, textures, elements).

### Rust USD crates (checked 2026-11-04)

The `openusd` crate (pure Rust, github.com/mxpv/openusd, v0.5.0) reads usda/usdc/usdz and
lists write support, but explicitly has no API stability before 1.0. v0.1 therefore writes
USDA text directly (simple, debuggable, no dependency risk). Revisit `openusd` for USDC
output later.

## Disk

20 GB free on the data volume at the first check, 67–68 GB later in the session (something
outside this folder freed space). At ~266 MB of USDA per dense region, the full overworld
(1303 non-empty region files) would need on the order of 350 GB as USDA, so it was not exported.
USDC and greedy meshing are needed first.

## Decisions taken in v0.1 (could reasonably go either way)

* **References, not payloads** for chunk/region layers. Simpler; Blender loads everything anyway.
  Swapping to payloads per region is a one-line change in `usd.rs`.
* **Every layer authors `/World`**, and the reference arcs map /World→/World. This keeps absolute
  material bindings valid while still using references (references to per-chunk prims would
  break bindings to materials outside the referenced prim).
* **Region layers in between** root and chunks: keeps the root small for whole-world exports and
  gives a natural unit for payloads, LOD and incremental re-export.
* **One material per texture stack, not per block type.** Blocks that share a texture (planks,
  stairs, slabs) share a material, and multi-texture blocks (grass, logs) get one mesh per texture.
  Avoids texture atlases.
* **Open cut edges.** Neighbours outside `--region` are still used for culling, so the export's
  side walls are open cross-sections. Caves reachable from the outer tile wall are kept on
  purpose (conservative), so cave fragments are visible through the open sides.
* **Bbox check tolerance.** Block models may reach past their cell (wall torches lean 1/16 into
  the support block). The verifier accepts ≤ 0.5 block overhang and prints it.

## Test results (2026-11-04, M-series Mac, 14 cores)

| Run | Chunks | Faces | USDA | Time | Chunks/s | Peak RSS |
|---|---|---|---|---|---|---|
| 4×4 near spawn | 16 | 81 452 | 5.4 MB | 0.13 s | 119 | 58 MB |
| 16×16 across rx −1/0 border | 256 | 583 489 | 38 MB | 0.24 s | 1089 | 92 MB |
| 16×16, `--no-cave-cull` | 256 | 702 070 | 46 MB | – | – | – |
| 16×16, `--no-wall-seeds` | 256 | 446 159 | 29 MB | – | – | – |
| region r.-1.-1, 14 threads | 1024 | 4 246 612 | 266 MB | 1.21 s | 845 | 475 MB |
| region r.-1.-1, 1 thread | 1024 | 4 246 612 | 266 MB | 4.00 s | 256 | 452 MB |

1-thread and 14-thread outputs are byte-identical. Validation: 0 errors and 0 warnings (UsdValidation,
28 validators); the native `~/USD/bin/usdchecker` also reports Success.

## v0.1.1 additions (2026-11-04)

### Closed edges
* With `--region`, neighbours outside the box and cells below the world count as visible air,
  so the export gets cross-section side walls and a floor. Water bodies get side walls too, so
  sky light no longer leaks under the water at the edges.
* Cave flood fill in closed mode seeds the **boundary columns of the export box**, not the
  tile walls. Every path from the interior to the halo crosses the box boundary, so caves that
  are cut by a wall (and therefore visible) are kept and fully sealed ones are still culled.
* Cost: 16×16 test 583k → 756k faces (+30%); full region 4.25 M → 4.77 M (+12%).

### Water in Blender
Tested on Blender 5.3.0 with a small stage:
* The USD importer **ignores `outputs:mtlx:surface`** (MaterialX) and uses UsdPreviewSurface,
  with both `mtl_purpose` settings. A MaterialX network would currently do nothing for Blender.
* `inputs:opacity` becomes **Transmission Weight = 1 − opacity** (not Alpha). `inputs:ior` is read.
* Rendered variants on the 16×16 ocean area (in
  `export/v0.1.1_20261104-0958_16x16-closed-oldwater/water_test_*`): opacity 0.15 / 0.35 / 0.6
  get darker as transmission rises (Cycles doesn't bring refracted sunlight to the seabed
  without caustics, so you look at an unlit floor). 0.85 and 1.0 look like the in-game water;
  0.85 keeps a hint of transmission → new default, configurable with `--water-opacity`.

### Test results v0.1.1 (closed edges, water 0.85)

| Run | Chunks | Faces | USDA | Time | Chunks/s | Peak RSS |
|---|---|---|---|---|---|---|
| 4×4 near spawn | 16 | – | 7.5 MB | 0.12 s | 139 | 63 MB |
| 16×16 across rx −1/0 border | 256 | 755 859 | 48 MB | 0.25 s | 1007 | 97 MB |
| region r.-1.-1, 14 threads | 1024 | 4 774 817 | 297 MB | 1.08 s | 949 | 475 MB |
| region r.-1.-1, 1 thread | 1024 | 4 774 817 | 297 MB | 4.39 s | 233 | 451 MB |

All runs: UsdValidation 0 errors / 0 warnings, bbox match (region: 0.058 torch overhang),
1- and 14-thread outputs byte-identical, Blender import polygon count = USD face count.

## v0.1.2 additions (2026-11-04): USDC output

### Choice: openusd crate instead of an own crate writer
`openusd` is now at **0.8.0** (it was 0.5.0 in the v0.1.0 check). It reads and writes usda/usdc/usdz,
its composition and binary parsing pass the AOUSD Core Spec 1.0 suites, and it has a `CrateWriter`
(crate version 0.12.0, LZ4 for section tables and integer arrays). That beat hand-writing the
crate format. Integration is the simplest possible: the existing USDA text of each chunk is
parsed by openusd's text reader and re-encoded by its crate writer. Only chunk layers go binary;
root, region and material layers stay USDA.

Risk: openusd promises no API stability before 1.0. The usage is 4 calls in `usd::write_layer`
and is pinned by `Cargo.lock`.

### Results (full region r.-1.-1, 1024 chunks, closed edges)

| | USDA (v0.1.1) | USDC (v0.1.2) |
|---|---|---|
| chunk layers on disk | 297 MB | 106 MB (2.8× smaller) |
| export time, 14 threads | 1.08 s | 1.87 s |
| export time, 1 thread | 4.39 s | 11.06 s |
| pxr: open stage + read all points/indices | 4.4 s | 0.96 s (4.6× faster) |
| Blender 5.3 import (noisy, 2 runs) | 20.5 / 25.9 s | 24.2 / 13.5 s |

* Same content: `compare_stages.py` on the 16×16 area exported as USDA and as USDC finds
  5022 prims and 133 867 properties with **0 differences**.
* Size parity with Pixar's writer: the same 256 chunk layers converted by pxr (`Sdf.Layer.Export`,
  crate 0.8.0) are 16 MB, openusd's are 17 MB.
* pxr 26.08 (usd-core) and Blender 5.3 read crate 0.12.0 without problems.
* Blender's import time is dominated by building ~27 k Blender objects, not by parsing USD,
  so it barely changes.
* The extra export time is the text round trip (`mesh_write` 0.35 s → 1.12 s). Next step: author
  the SdfData directly (or write the crate ourselves) to skip text formatting and parsing.
* Full overworld estimate: 1303 region files × ≤ 106 MB ≈ ≤ 140 GB (many regions are sparser).
  That is still more than the ~65 GB free, so greedy meshing is needed for whole-world exports.

## v0.1.3 additions (2026-11-04): greedy meshing

### How
* Each baked block quad gets a merge key (`greedy::merge_info`): axis-aligned normal, all corners
  on one plane, corners exactly the unit square in the other two axes, and an affine UV map with
  integer origin and a unit integer basis (|det| = 1, one whole texture per cell, any rotation
  or mirroring). Fluid faces get the same key on the fly: water surfaces (plane 14/16) merge,
  partial-height water sides do not.
* Per chunk, mergeable faces go into buckets (material, key, plane). Each bucket is rasterised
  on its bounding grid and merged with the standard row-run + grow-down greedy algorithm.
  Merged UVs extend the same affine map, so st runs beyond 1 and the `repeat` wrap tiles
  exactly as before.
* Never across chunk borders, so chunk layers stay independent (incremental export, LOD).
* T-junctions: merged rectangles meet small faces at unshared vertices. Coordinates are exact
  (integers and k/16), so there are no cracks; the renders show none.

### Verification
* Unit test: for all 6 directions × 4 UV rotations, every cell of a merged 3×2 rectangle samples
  the same texels as its own face (mod 1) and the winding/normal is kept. Further tests: L-shapes
  and material boundaries, rejection of partial/tilted/sub-rect faces, 16×16 floor → 6 quads.
* `compare_area.py` greedy vs. v0.1.2 (non-greedy, otherwise identical settings): **same area in
  every (material, direction) group**: 401/401 groups on 16×16 and 980/980 on the full region.
* Render pixel diff vs. v0.1.2: 4×4 mean 0.04/255 (0.01% of pixels > 24), region mean
  0.11/255 (0.002%). The remaining pixels are sub-pixel sampling along block edges that are now
  inside one quad.

### Results

| | v0.1.2 (USDC) | v0.1.3 (USDC + greedy) |
|---|---|---|
| 4×4 faces / chunk layers | 118 916 / 2.8 MB | 37 207 (3.2×) / 1.7 MB |
| 16×16 faces / chunk layers | 755 859 / 17.1 MB | 310 505 (2.4×) / 11.3 MB |
| region faces / chunk layers | 4 774 817 / 106 MB | 1 810 555 (2.64×) / 68 MB |
| region export, 14 threads | 1.87 s | 1.99 s |
| region export, 1 thread | 11.06 s | 7.37 s |
| region Blender import | 13.5–24.2 s | 12.4 s |
| region peak RSS | 499 MB | 486 MB |

Files shrink less than faces (1.56×): shared points and the st/normal arrays don't scale with face
count, and the first-pass merge leaves non-mergeable geometry (plants, leaves edges, slabs,
stairs, cross-sections of ore patches) as is.

Full-overworld estimate: output/input ratio on r.-1.-1 is about 68 MB / 10.6 MB ≈ 6.4. With 9.1 GB of
overworld region files that is about 58 GB, too close to the ~65 GB free, so it was not run. A sparse
region would be a cheaper sample for a better estimate.

## v0.1.4 additions (2026-11-04): transparency fix, biome tints, block entities

### Glass was missing: new 26.x texture syntax
Minecraft 26.x model JSON allows `"all": {"sprite": "block/glass", "force_translucent": true}` instead
of a plain string. 110 vanilla models use it: every glass block and pane (all 16 colours) and all
redstone dust models. v0.1.0–v0.1.3 only read strings, so these blocks silently had **no geometry**
(they showed up in `states_without_geometry` next to the real block entities). Fixed in `model.rs`.
Effect on r.-1.-1: +790 k glass faces before the cull fix below. The orange and white towers in the
renders are clad in stained glass that was simply absent before.

### Coincident-face culling (panes, bars, posts)
Pane up/down faces have no cullface, and pane edges only cull against full blocks. A pane facade
therefore kept a face pair at every block joint, visible through the glass as lines. New rule: a quad
lying on the block boundary is dropped when the neighbour has a quad with exactly the same footprint
on the touching side, **and** that neighbour quad is opaque or both blocks are the same type (the
game's rule for panes/bars/glass). Leaves are excluded, like the game's fancy leaves. Stone next to
leaves or glass keeps its face (that is a unit test).

### Transparency in Blender 5.3
Connected texture alpha → Principled **Alpha** (blended); glass (binary alpha) uses the threshold
path → clean cutout. White stained glass (alpha 0.4 per face, two faces per pane) reads milky, like
in game. `blender_render.py` now sets `transparent_max_bounces = 64` for deep glass/leaf stacks.

### Biome tints
* Chunk sections' `biomes` palette (4×4×4 cells, bits = ceil(log2 n), min 1) is read and kept in the
  tile at 4× resolution.
* Per biome: `data/<ns>/worldgen/biome/<id>.json` from the jar: temperature/downfall → colormap lookup
  (grass, foliage, dry_foliage) unless `effects.*_color` overrides; `grass_color_modifier` swamp
  (fixed #6A7039, TODO noise) and dark_forest; `water_color`. 26.x writes colours as "#rrggbb".
* Per block: average over (2r+1)² columns at the block's y (game default r = 2), quantised to steps
  of 8 per channel. Each (texture template, colour) is a material with the tint baked into its PNG.
  Greedy merging still works inside a biome; borders become material borders.
* r.-1.-1: 12 biomes → 156 tint materials (483 materials total).

### Block entities
Geometry comes from replicating the game's `ModelPart.Cube` UV unwrap (face → texture region and
corner order), part offsets/rotations, and each renderer's pose stack. Close-up renders confirm:
chests (lock, lid seam, double chests join), beds (pillow at head end, frame, legs), heads (upright
face, facing correctly), signs, shulker boxes, banners. Text, patterns and skins (NBT) are TODO.

### Determinism
`materials.usda` listed materials in creation order, which depends on which chunk the parallel loader
saw first. It is now sorted by name, so the whole output (chunks, regions, materials, textures) is
byte-identical between 1 and 14 threads (only the recorded command line in world.usda differs).

### Results (r.-1.-1, closed edges, greedy, USDC)

| | v0.1.3 | v0.1.4 |
|---|---|---|
| faces | 1 810 555 | 2 107 003 (glass, entities, tint borders) |
| chunk layers | 68 MB | 77 MB |
| materials | 266 | 483 (156 tinted) |
| export, 14 threads / 1 thread | 1.99 s / 7.4 s | 2.20 s / 9.0 s |
| states without geometry | 21 (incl. all glass) | 0 |
| Blender import | 12.4 s | 14.7 s |

## v0.1.5 additions (2026-11-04): sign text and banner patterns

### Data in this world
* 26.x stores sign lines as plain NBT strings in `front_text/back_text.messages` (+ `color`,
  `has_glowing_text`). Older JSON-string and NBT-compound text components are also handled.
  4 region files around spawn hold 178 signs with text, German with umlauts included.
* Banner `patterns`: list of `{pattern: "minecraft:rhombus", color: "cyan"}` (an inline compound with
  `asset_id` is accepted too). The banners here use the 8-layer ominous-banner pattern.

### How
* `font.rs`: loads `assets/minecraft/font/default.json` with its `reference` chain; `bitmap` providers
  (ascii, accented, nonlatin_european) and `space` advances, glyph metrics like the game's BitmapProvider
  (advance = round(used px × scale) + 1). The unihex (unifont) provider is not supported.
* `bentity.rs`: per block entity, during meshing (geometry depends on NBT, not on the block state):
  * sign text: one quad per glyph, placed with SignRenderer's transforms (line height 10, centred,
    0.0467 in front of the board, back text rotated 180°, none on the back of wall signs). Colour =
    dye text colour × 0.4; glowing → `MatKind::Glow` (cutout + emissive), black glowing → #F0EBCC.
  * banner flag: layers banner_base + base(dye) + every pattern (tinted) composited into one texture.
    The pole and bar stay per-state geometry.
* Materials for extras are created in a sequential pre-pass per tile (like tints), so meshing stays
  parallel and deterministic.

### Bugs found by the tests
* An 8-pattern banner made a 10-layer material name longer than 255 characters → "File name too long". Names over
  64 characters are now shortened and suffixed with an FNV hash (`export/v0.1.5_20261104-1101_banners` is the
  failed run, kept with a note).
* The first sign picked for a close-up ("Folgt doch mal … drück F3+T") turned out to be **walled in** in
  the world itself (cobbled deepslate directly in front). The export was right.

### Lighting note
Enclosed rooms render black in Cycles: light-emitting blocks (torches, lanterns, glowstone, sea
lanterns…) are not emissive yet, so only the sun lights the scene. `blender_render.py lamp=W` adds a
camera light for checks. Emissive block lights are a good next step.

### Results (r.-1.-1)
2 107 710 faces (+707 glyph quads), 487 materials, 77.2 MB, 2.03 s on 14 threads, 711 glyphs, 0 missing
characters, 0 states without geometry; output byte-identical for 1 vs 14 threads. 42 unit tests.

## v0.1.6 additions (2026-11-04): emissive block lights

### How emission gets into Blender
Test stage in Blender 5.3: `emissiveColor` connected to a UsdUVTexture with `inputs:scale = (6,6,6,1)` is
imported as Image Texture → Vector Math (multiply 6) → Emission Color. So emission brighter than 1.0 works
through plain UsdPreviewSurface; the emission texture itself stays an 8-bit PNG.

### Rules
* `light.rs`: vanilla light levels, including state-dependent ones (`lit`, `candles`, `pickles`,
  `charges`, `berries`, oxidation of copper bulbs).
* Emission mode: Full (glowstone, sea lantern, shroomlight, froglights, lit redstone lamp, lava, fire,
  end rod, nether portal), otherwise Masked: pixels with luminance ≥ 65 % of the texture's brightest pixel.
* If a light block uses a dedicated glow texture (name ends in `_on`, or contains `_lit`/`_fire`, starts
  with `fire`, or is `jack_o_lantern`), only those faces emit: furnace front, jack o'lantern face, campfire
  fire/lit logs. (A first build matched "fire" inside "campfire_log"; fixed and covered by a test.)
* Strength = light_strength × level/15 × boost, boost = clamp(0.25 / emitting texture fraction, 1, 30).
  Glowstone = 4.0, a torch ≈ 13× more per pixel because only a few flame pixels glow.
* Emissive variants are separate materials (`<name>_l<level>`), so a pumpkin side never glows just
  because a jack o'lantern uses the same texture.

### Results (r.-1.-1)
17 emissive materials (torch, lantern, glowstone, sea lantern, shroomlight, campfire fire/lit logs,
redstone torch, glow lichen, magma, lava, nether portal, enchanting table, amethyst, brown mushroom).
Geometry unchanged (2 107 710 faces); output identical for 1 vs 14 threads. Night render (moon 0.03, 96 spp):
the server's torch-lit city, glowing tower interiors through stained glass, lava pockets in the cut walls.

### Calibration / TODO
* `--light-strength 4` is chosen by eye for night renders with exposure +1.5; no physical calibration
  against in-game light levels yet.
* Many small emitters converge slowly in Cycles. Optional UsdLux sphere lights for torches/lanterns would
  help other renderers too (TODO in light.rs).
* Export timing looked slower (3.1 s) during a load spike (load average 42 from other processes);
  back-to-back runs of v0.1.5 and v0.1.6 are equal (2.1–2.5 s).

## v0.1.7 additions (2026-11-04): faster USDC writing

### What changed
1. **Direct SdfData authoring.** `usd::chunk_data` builds the chunk layer as an `openusd::sdf::Data`
   with exactly the specs, fields and value types openusd's USDA parser produces from `chunk_text`
   (pseudo-root metadata, `specifier`/`typeName`/`primChildren`/`propertyChildren`, typed
   `default` values, `interpolation`, uniform `variability`, prepended `apiSchemas`, explicit
   `targetPaths`, `customData`). `-0.0` is written as `0` like the text writer. The text path
   (`chunk_text`) stays for `--format usda` and as the reference.
2. **In-memory encoding.** openusd's crate writer seeks back to patch offsets; every seek flushed the
   `BufWriter`, which showed up as ~12 % of samples in `write`/`lseek`. The layer is now encoded into a
   `Vec` and written with one call.
3. **Fast hashing** (`rustc-hash` FxHashMap) for the vertex/UV/normal dedup maps and the greedy buckets
   (SipHash was visible in the profile). The greedy buckets are sorted before merging, so the output is
   unchanged.

### Verification
* Unit test: direct data == parsed text for every spec/field/value (incl. -0.0, odd floats, two meshes),
  plus write → read round trip through the crate format.
  Crate *bytes* differ from the text path's, because fields are inserted in a different order (table
  layout only).
* Real data: full region r.-1.-1 compared with pxr against v0.1.6 (text round trip):
  34 670 prims, 965 828 properties, **0 differences**. Validation passes, Blender imports the same
  2 107 710 polygons; output byte-identical across 1/14 threads and across repeated runs.

### Timing (alternating v0.1.6 / v0.1.7 back to back, 3 runs each, best shown)

| r.-1.-1 | v0.1.6 | v0.1.7 |
|---|---|---|
| total, 14 threads | 2.36 s | 1.43 s (−39 %) |
| mesh+write, 14 threads | 1.57 s | 0.63 s |
| total, 1 thread | 8.87 s | 5.23 s (−41 %) |
| mesh+write, 1 thread | 7.57 s | 3.96 s |

### What is left
* The cave flood fill (0.5 s, single-threaded) is now about a third of the 14-thread time. Parallelising it
  per vertical slab, or seeding from the heightmap, is the next CPU win.
* Blender's import (~14.6 s) is dominated by creating ~32 k objects (one mesh per material per chunk).
  Fewer, larger meshes (e.g. per region and material) would help Blender more than any further writer work.

## v0.1.8 additions (2026-11-04): LODs

### Design (picked the simpler options, flagged in the report)
* **USD variant sets** on each chunk prim (`lod = full | lod1 | lod2 | lod3`) instead of separate LOD
  files: one layer per chunk stays the unit for incremental export, and every USD tool can switch.
* **Selection in a sublayer** (`lod_selection.usda`, overs only for non-full chunks). Opinions in the root
  layer stack beat the chunk layers' default (`full`), so one small file controls the whole scene. Blender
  imports exactly the selected variants.
* **Re-voxelisation** at 2/4/8: a cell is filled if ≥ 3/8 of its in-box blocks are structural (some full
  side) or fluid; solid vs fluid by majority; representative = most common block of the topmost solid
  layer; per-direction materials from that block's largest quad facing the direction (tints and emission
  kept). Faces culled against opaque coarse neighbours and coarse cave visibility, greedy-merged; UVs × f;
  geometry clamped to the export box (bbox stays exact).
* Openusd variant data layout (probed): prim fields `variantSetNames` (prepended StringListOp),
  `variantSetChildren`, `variantSelection`; spec `/c{lod=}` (VariantSet, `variantChildren`); specs
  `/c{lod=full}` (Variant, `primChildren`); meshes at `/c{lod=full}<name>`. Text and data writers are
  unit-tested equal for the variant layout too. Without `--lod` the output is unchanged.

### Results (r.-1.-1, centre -240,-144, distances 128/256/512)
| | full | lod1 | lod2 | lod3 |
|---|---|---|---|---|
| quads (whole region) | 2 107 710 | 310 991 | 75 180 | 12 175 |
| chunks selected | 208 | 464 | 352 | 0 |

* Selected scene in Blender: 703 966 polygons (−67 %), 21 509 objects (was 32 641), import 13.2 s.
* Disk: chunk layers 77 → 112 MB (+45 %, all four levels stored).
* Export time 1.5 s → 6.8 s (14 threads): LOD classification re-reads f³ blocks per coarse cell for three
  factors. Next: build lod2/lod3 from lod1's coarse grid instead of from blocks (TODO in lod.rs).
* Validation 0 errors, bbox exact.

### Not done
* Point LOD (one point per surface column) for very distant chunks (TODO(lod-points)).
* LOD transitions are hard edges between chunks of different levels (small cracks/steps at the border are
  possible where coarse cells fill differently).

## v0.1.9 additions (2026-11-04): faster LOD build, UsdLod, live switching in usdview

### Faster LOD build
* Profile (1 thread): the inlined LOD classification was >55 % of samples, malloc/free ~7 %.
* Fast path: a per-tile column heightmap; a coarse cell entirely above the highest block of its
  footprint is air and sky-visible without reading blocks. No per-cell `Vec`; per-state lookup tables.
* Full region with `--lod`: 3.22 → 2.11 s (14 threads, same session load), later 1.83 s; 1 thread 12.8 → 9.6 s.
* **Bug found while checking: v0.1.8's LOD output was not deterministic** (16 of 4096 chunk files
  differed between identical runs). Ties for the representative block were broken by state id, and ids
  depend on the parallel load order. Ties now use the sorted block-state key. Repeated runs and 1 vs 14
  threads are byte-identical.

### UsdLod instead of variant sets
* OpenUSD 26.08 ships `UsdLod` (LODRootAPI, LODDistanceHeuristic, LODScreenSizeHeuristic, LODOverrideAPI);
  the release notes say "Support for LOD must be implemented in the renderer. Hydra support is under
  development". So the schema is the right place for the data, but no stock viewer switches by itself yet.
* Layout per chunk: `c_X_Z/Lod` (LODRootAPI, `lod:default:index`, `lod:heuristics` → `../LodDistance`), items
  `full|lod1|lod2|lod3` (non-default items `visibility = invisible`, as the schema's legacy-compatibility
  section recommends), `c_X_Z/LodDistance` (`LODDistanceHeuristic`, `lod:domain = imaging`, `center` = chunk
  centre / middle of the full geometry, `thresholds` = `--lod-distances`). Text and direct-data writers are
  unit-tested equal. pxr's own `DistanceHeuristicQuery.ComputeLOD` gives the expected levels.
* Default distances raised to 256 / 512 / 1024 blocks (were 128 / 256 / 512).

### usdview plugin (`tools/usdview_lod/`)
* `duerer_lod.LodSwitcher`: collects LOD roots (0.7 s for 1024), evaluates the official distance query with
  4-block hysteresis, writes `visibility` opinions into a given layer for roots whose level changed
  (0.02–0.14 s per update for 1024 roots).
* usdview plugin (`plugInfo.json` + `duererLod` package): menu Dürer LOD with Live LOD (250 ms timer,
  only re-evaluates after the camera moved ≥ 1 block), Apply once, Clear. Loads in usdview 26.08
  (startup test with `--quitAfterStartup`). Interactive behaviour not tested by me; needs a person at usdview.
* `tools/lod_select.py`: same evaluation for a fixed camera → `view_<name>.usda` (+ camera prim) for
  usdrecord/Blender. Hydra (Storm) renders from two cameras: `render_lod_cam_sheet.png` in the run folder.

### Blender
`import_visible_only` (default on) imports exactly the visible item per chunk: 1.55 M polygons for the
static selection around spawn (672 full, 352 lod1 chunks).

### Cycles for Hydra (usdview) – environment setup, outside this project (2026-11-04)
Requested by the user; these changes are in the home folder, not in `duerrer/`:
* `brew install git-lfs ninja`.
* `~/cycles-src`: Cycles main (3eb35f8, 2026-10-26) + Blender's precompiled macOS arm64 libraries
  (`make update`, 1.3 GB). Built with `cmake -DPXR_ROOT=... -DWITH_CYCLES_OSL=OFF` (per BUILDING.md: no OSL
  or NanoVDB with a repository USD). Metal GPU device enabled by default.
* **Conflict 1:** `~/USD` is built with TBB 2020.3; Cycles' libraries need oneTBB. Both are
  `@rpath/libtbb.dylib`, so they cannot share a process → hdCycles failed to load in `~/USD`'s usdview.
* `~/USD-onetbb`: OpenUSD 26.08 rebuilt from `~/USD-src` with `build_usd.py --onetbb --materialx` (same
  options as `~/USD` otherwise, 70 min, 1.7 GB). `~/USD` is unchanged.
* **Conflict 2:** build_usd.py fetches oneTBB 2021.12; Cycles' Embree needs a 2022 symbol. oneTBB is
  backward binary compatible within libtbb.12 (the 2022.3 runtime exports all 2021 symbols, checked with `nm`),
  so `~/USD-onetbb/lib/libtbb*.12/.2.12.dylib` were replaced with Cycles' 2022.3 runtime (install names set,
  ad-hoc re-signed; originals in `~/USD-onetbb/lib/tbb-2021.12-backup/`). USD itself works on it (stage +
  bbox check).
* Cycles rebuilt against `~/USD-onetbb` → `~/cycles-src/install-onetbb/hydra`. usdview lists
  `--renderer {Cycles,Storm,GL}`, loads hdCycles, starts with the Dürer LOD plugin; `usdrecord --renderer
  Cycles` renders the LOD stage (`render_cycles_hydra_spawn.png`, 960 px, 2 min on CPU).
* Known: hdCycles ignores `opacityThreshold` (cutouts become soft alpha); textures are linear-filtered;
  the export has no lights, so Cycles uses default lighting (no sky).
* `tools/usdview_lod.sh` uses `~/USD-onetbb` + Cycles automatically when present (override: `DUERER_USD`).

## v0.1.10 additions (2026-11-05): Cycles look and speed, LOD walls and seams

### Cycles in usdview
* **CPU only by default:** hdCycles picks its device from the render setting `cycles:device` or the env var
  `CYCLES_DEVICE` and falls back to CPU. The launcher now sets `CYCLES_DEVICE=METAL`. Same 960-px view:
  CPU 124 s, Metal 35 s (first Metal use: ~4 min kernel compile, cached afterwards).
* **Materials:** hdCycles' UsdPreviewSurface translation (2026-10) ignores `opacityThreshold`, maps
  `emissiveColor` to the old socket name `emission` (so the connection is dropped; current name
  `emission_color`), ignores UsdUVTexture `scale`, and filters textures linearly. New `materials_cycles.usda`
  adds a native network per material (`outputs:cycles:surface`: `cycles_uvmap` → `cycles_image_texture`
  [interpolation closest] → `cycles_principled_bsdf`, cutout = `cycles_math greater_than 0.5` on alpha,
  emission texture + `emission_strength`, water transmission). It is a separate layer because `cycles_*`
  ids are not in USD's Sdr registry (UsdValidation `MissingShaderIdInRegistry`); `world.usda` stays valid.
* **Lighting:** without scene lights usdview/usdrecord use a camera headlight → flat, washed-out image.
  `lights.usda` (sun DistantLight + sky DomeLight). Units: hdCycles multiplies DistantLight intensity by 4
  and other lights by π, so sun 1.0 / sky 0.25 ≈ Blender sun 3.5–4 / background 0.8.
* `world_cycles.usda` = [lights, materials_cycles, world]; the launcher opens it automatically with Cycles.
* usdview's Hydra Settings dialog does not scroll; the Dürer LOD menu has Cycles presets instead.

### LOD fixes
* **One-block walls** (glass facades, panes): cells are kept if solid blocks cover ≥ 1/2 of the cell's
  side view along x or z (bitmask projections), not only by volume. Panes, bars, fences count as "thin
  solid" (cullface quads, ≥ 12 px tall); flat decor (carpets, rails) and plants still do not.
* **Water seams:** fluid cells keep the real surface height (top fluid block + 14/16, or the cell top when
  water continues above) and are written exactly instead of snapped to the coarse grid; a cell is water if
  ≥ 1/2 of its columns hold fluid above the solids, so lake surfaces survive at every level. LOD and
  full-detail water meet at the same height.
* **Terrain cracks:** at chunk borders a coarse side face is kept wherever the real neighbouring terrain is
  lower than the cell, so neighbouring chunks at another level never leave a gap.
* Unit tests: wall kept at f=2/4/8 with exact extents; LOD water top = 5 + 14/16 at every level.

## v0.1.11 additions (2026-11-05): sky texture, normals, screen-space LOD

* **Sky texture:** Storm warns "Dome light has no texture asset path" every frame for a colour-only
  DomeLight. `lights.usda` now uses a 128×64 lat-long sky gradient (`textures/sky.png`); 0 warnings.
* **Normals:** meshes shared points between faces with different normals (a block's top and side).
  Renderers or importers that compute smooth vertex normals then averaged across block edges (dark,
  gradient shading). Points are now only shared between faces with the same normal; a test checks that
  per-point averaging reproduces the exact face normals.
* **Popping:** distance thresholds switch while a coarse cell is still several pixels on screen. The
  usdview plugin now selects per chunk the coarsest level whose cells project to ≤ N px
  (N = 1/3/8, default 3) for the camera's vertical FOV and the viewport height, using the distance to the
  chunk's bounding box, with ±20 % hysteresis. Consequence (honest): at 1080p / 40° FOV a 2-block cell
  stays above 3 px until ~1200 blocks away, so a single 512-block region renders entirely in full detail;
  LODs matter for large exports. `lod_select.py --pixels N --height H` does the same for fixed cameras.
  Smooth cross-fading between levels is not possible in Storm/Cycles today (UsdLod blendThresholds are not
  evaluated by Hydra).
* Chunk prims carry `customData` `yMin`/`yMax` (LOD exports only) so the plugin can build chunk boxes
  without reading every mesh extent (4.6 s → <1 s for 1024 chunks).

## Large export (v0.1.10, 2026-11-05): 4096 × 4096 blocks with LODs
`--region=-2304,-2176,1791,1919 --lod`: 64 regions, 65 536 chunk layers, 114.7 M full-detail faces,
6.74 GB (all four levels), **70 s** on 14 threads (935 chunks/s), peak RSS 1.38 GB.

* **OCIO:** without `$OCIO` Cycles has no `sRGB` colourspace and reads the textures as linear (washed-out
  colours, warning spam). `tools/usdview_lod.sh` points `OCIO` at Blender's bundled config.

## v0.1.12 (2026-11-05): streaming large exports (payloads + overview)

**Problem:** the 4096×4096 export (65 536 chunks) has ~74 mesh prims per chunk (4 LOD levels × one mesh
per material), ~4.8 M prims. With references usdview composes all of them on open, whatever LOD is
visible. **Fix (LOD exports):**

* **Payloads per chunk.** Region layers hold one prim per chunk with `payload = @../chunks/c.X.Z.usdc@
  </World/Chunks/c_X_Z>` and customData (chunkX/Z, tileX/Z, yMin/yMax), so tools can place unloaded chunks.
* **Material bindings through a payload:** USD drops relationship targets outside the payload's prim
  ("refers to a path outside the scope of the payload … Ignoring"). Chunk meshes now bind to
  `c_X_Z/Looks/<mat>`, Materials with `inherits = </World/Materials/<mat>>`. Inherit arcs to paths outside
  the payload act as global classes, so the full network (and the Cycles overrides from
  materials_cycles.usda) composes in. Cost: one Material prim per chunk and material (Storm/Hydra see
  more material sprims; Blender imports with name-collision handling).
* **Overview:** the coarsest level (lod3, 8-block cells) of all chunks of an 8×8-chunk tile merged into one
  mesh per material (`MeshBuf::append`), one USDC layer per region. 4096 area: 1 024 tiles, 1.35 M quads,
  32 455 meshes, 72 MB. `/World/Overview` is authored invisible; the plugin makes it visible.
* **Hierarchy matters (measured):** with all 64 region + 81 overview references on `/World`, loading 128
  chunks took **5.0 s**; USD composes every descendant against all arcs of its ancestors. With one prim per
  region (`/World/Regions/r_X_Z`, `/World/Overview/r_X_Z`) it takes **0.09 s** (same machine, same load).
* **Plugin streaming:** tiles whose overview cells would appear larger than 6 px are candidates; the nearest
  `budget` (default 24 tiles = 1 536 chunks) are loaded, 2 new tiles per 250 ms tick, far ones unloaded
  (±20 % hysteresis). Loaded tiles hide their overview tile; chunk levels inside are chosen in screen space.
* **Launcher:** `--unloaded`, `--renderer Storm` (unless `--renderer` given; Cycles via the renderer menu)
  and `DUERER_LIVE_LOD=1` (plugin switches Live LOD on after start). `DUERER_STREAM=0` = load everything.

**Measured (4096×4096, machine under heavy background load, load average 60–70):**

| | v0.1.10 (references) | v0.1.12 (payloads + overview) |
|---|---|---|
| export | 70 s, 6.4 GB | 141 s (load), 8.8 GB (normals split +30 %, Looks) |
| open (pxr, unloaded) | all 4.8 M prims | 1.4 s, 102 k prims |
| usdview: open stage / first image | not measured (minutes) | 1.5 s / 4.7 s |
| stream 24 tiles around camera | – | 12 steps, 0.14 s each |
| move 1000 blocks | – | 13 steps, 1.8 s |

Non-LOD exports keep the reference layout unchanged.

## v0.1.13 (2026-11-05): fluid navigation while streaming

User report on v0.1.12: opens fast, but moving the camera is very laggy. Measured with Storm
(UsdAppUtils.FrameRecorder, 960 px; includes ~0.03 s readback) on the 4096×4096 export:

| | v0.1.12 | v0.1.13 shared materials | + load only at rest |
|---|---|---|---|
| prims per loaded chunk | 324 | 82 | 82 |
| Hydra materials | one per chunk × material (~46 k for 24 tiles) | 2 065 shared | 2 065 shared |
| first frame, 24 tiles loaded | 24.2 s | 10.3 s | (filled while resting) |
| static frame | 0.10 s | 0.08 s | 0.06 s |
| plugin step when tiles change | 7.4 s | 0.8 s | 0.01 s |
| frame after a tile change | 67 s (22 unloads + 2 loads) | 31 s | – |
| unload / load one tile (frame) | – | 2.7 s / 0.7 s | not while moving |
| flight, 960 blocks in 60 ticks | – | frames 2.3–9.2 s | **0.05–0.08 s, 0/60 > 0.3 s** |
| fill 24 tiles at rest | – | – | 25 ticks × ~0.7 s |

Causes and fixes:
1. **Per-chunk material copies** (v0.1.12 `Looks`, needed because bindings across a payload are dropped):
   ~240 extra prims per chunk (inherited shader networks) and one Hydra material per chunk and material,
   which Storm cannot batch. Now meshes inherit `/World/Materials/_bind_<mat>`, a class holding only the
   binding relationship; the inherited target composes unchanged (global class), materials are shared.
2. **Loads/unloads are expensive in Storm, visibility is cheap.** Each change of the loaded set costs a
   roughly fixed ~0.4–0.7 s (16 chunks 0.48 s, 64 chunks 0.71 s: draw batches over the whole scene are
   rebuilt), unloading a tile ~2.7 s. The plugin therefore: hides far tiles instead of unloading them
   (unload only above 3× the budget, farthest first, one per tick, never while moving), loads only while
   the camera rests (no translation ≥ 1 block, no rotation/zoom change since the last tick), one whole tile
   per tick, invisible until complete, then swaps overview → chunks in one cheap visibility change.

Remaining: while the camera rests and tiles fill in, the view updates at ~1.5 fps until the budget is
loaded (~18 s for 24 tiles); flying beyond the loaded area shows the overview until you stop. Fewer prims
per chunk (e.g. one mesh per chunk level with all materials via a texture atlas) would cut the per-load cost
further but conflicts with greedy-meshed repeating UVs; not done.

## v0.1.14 (2026-11-05): tile layers, whole-world export to an external SSD

Target: the whole overworld (1 345 region files, 8.5 GB of .mca) on an external SSD
(`/Volumes/T7_01`, exFAT, **128 KB clusters**, USB).

* **One file per tile instead of per chunk.** ~1.3 M chunk files would each occupy ≥ 1 cluster (128 KB;
  chunk layers average ~130 KB) and exFAT directories slow down with hundreds of thousands of entries.
  LOD exports now write `chunks/r.X.Z/t.X.Z.usdc`: the 64 chunks of an 8×8 tile under `/Tile`
  (`usd::chunk_into` writes a chunk prim into any SdfData). Region layers hold one payload prim per tile
  (`/World/Chunks/t_X_Z` → stage `/World/Regions/r_X_Z/t_X_Z`). Chunks are meshed in parallel per
  region as before, then the tile layers are written in parallel.
  4096×4096: 6 719 files instead of ~65 k chunk layers, 84 s instead of 132 s (also less machine load),
  9.2 GB on exFAT. Peak RSS 4.0 GB (a region's meshes are held until its tiles are written).
* **Static LOD choice moves into the region layers** (overs inside each tile prim, composed only when the
  tile is loaded). `lod_selection.usda` would have been ~400 MB of text for 1.3 M chunks.
* **Plugin:** streams tile prims (one payload and one visibility opinion per tile instead of 64).
  Same behaviour as v0.1.13: loads only while the camera rests, hides instead of unloading.
  4096 area from the SSD: open (pxr, unloaded) 0.62 s; flight 960 blocks: frames 0.05–0.07 s; fill 24
  tiles at rest: 25 ticks, ~0.5–0.9 s each.
* `--format usda` only affects non-LOD exports; LOD tile layers are always USDC.

### Whole overworld (v0.1.14, 2026-11-05) → /Volumes/T7_01/duerrer/v0.1.14_20261105-0910_whole-world-2

`duerer export … --lod --lod-center=-240,-144` (no --region): 1 345 region files, 1 334 272 chunks requested,
**907 449 exported**, 175 709 skipped (not fully generated), 0 errors. **1.63 billion** full-detail faces
(LOD levels 374 M / 87 M / 19 M), 6 633 materials, 15 108 tiles, overview 19 M faces in 1 139 layers.
**1 094 s (18.2 min)**, 829 chunks/s on 14 threads, peak RSS 5.0 GB, **127 GB** on the exFAT SSD.
A first attempt stopped after 23 s when the SSD volume dropped out and remounted (USB or the FSKit exFAT
driver; no error from duerer); the retry ran through. States without geometry: chain, decorated_pot,
dragon_wall_head, end_portal, grass (legacy id), oxidized_copper_golem_statue, spruce_(wall_)hanging_sign.

| (Storm, FrameRecorder 960 px) | 4096×4096 | whole world |
|---|---|---|
| open unloaded (pxr) | 0.62 s | 7.0 s (497 k prims) |
| plugin init | <0.1 s | 0.22 s |
| first frame, overview only | 1.5 s | 19.7 s (429 k overview meshes) |
| frame while flying | 0.05–0.07 s | 0.12–0.17 s |
| one tile load at rest | ~0.5–0.9 s | ~1.7–2.3 s |

Bottleneck now: the overview has one mesh per material per tile (429 k draw items); Storm's per-change
cost and the frame time scale with it. Next step: colour-only overview (one mesh per tile, per-face
displayColor from the material's average colour, ~15 k meshes, no textures needed at 8-block cells).

## v0.2.0 (2026-11-05): real-time viewer (`viewer/`, wgpu + winit) and `--viewer-cache`

Why: usdview + Storm with the streaming plugin reached ~7 fps on the whole world (v0.1.14: 20 s first frame,
~2 s per tile load), because Storm's cost scales with prim count and every payload load rebuilds draw batches.
v0.2.0 adds a dedicated rasteriser that reads a precomputed GPU cache; no USD at runtime.

### Cache (`duerer export … --viewer-cache | --cache-only`, `src/vcache.rs`)

* Per node and level one LZ4 blob of 20-byte vertices (u16 quantised position + u16 material id, snorm8 normal,
  f32 uv), opaque/cutout quads first, then translucent/water → one draw call per node and pass, one `pread`
  per node. Positions relative to the node origin (y origin −128, scale min(128, 32768/node size)).
* Levels 0–3 = the existing full/lod1/lod2/lod3 chunk meshes merged per 8×8-chunk tile (128 blocks).
  Levels 4–8 = coarse nodes of 256…4096 blocks, always 16×16 cells (16…256-block cells). Built by re-voxelising:
  `lod::mesh_chunk_lod_cells` returns the lod3 (8-block) cells of each chunk (class, opaque, cave visibility,
  resolved up/side/down materials incl. biome tints, water surface); each chunk becomes one 16-block column at
  once (keeps memory at ~12 bytes per cell, 907 k columns for the world), then 2×2×2 merges per level with the
  lod.rs rules (volume ≥ 3/8, wall = half the side covered, water surface, representative = most common top
  material of the top layer). Coarse nodes are greedy-meshed; at node borders a 2-cell skirt below the column top
  hides cracks against neighbours at other levels.
* Files: `tiles/r.X.Z.bin` per region (all tiles × 4 levels; exFAT-friendly: 1 139 files for the world),
  `coarse.bin`, `atlas.bin`, `manifest.json` (66 110 node rows for the world, parsed in 54 ms).
* Texture atlas instead of a plain texture array: Metal allows 2 048 array layers, the world has 6 633
  materials (tinted variants are separate textures). Every material is a 16 px tile in 1024 px pages of a 2D
  array (4 096 tiles per page), 5 mips built per tile (alpha-weighted box filter), plus emission pages.
  The shader picks the mip from the continuous UV derivatives, repeats per block with `fract(uv)` and uses
  `textureLoad` (nearest texel, no bleeding across tiles, greedy faces keep their tiling).
  Simplification: the 57 non-16 px textures (sign glyph/banner composites, 64–900 px) are resized to 16 px.

| cache | 4096×4096 (`--region=-2304,-2176,1791,1919`) | whole overworld |
|---|---|---|
| chunks | 65 536 | 907 449 (175 709 not fully generated skipped) |
| export (cache only, 14 threads) | **59 s**, peak RSS 2.5 GB | **797 s (13.3 min)**, 1 139 chunks/s, peak RSS 3.7 GB |
| coarse levels + atlas + manifest | 0.13 s | 0.9 s |
| size | 4.3 GB | **61 GB** (USD export v0.1.14: 127 GB) |
| quads full / lod1 / lod2 / lod3 | 114.7 M / 25.7 M / 6.0 M / 1.35 M | 1 635 M / 374 M / 86.5 M / 18.9 M |
| quads level 4 / 5 / 6 / 7 / 8 | 171 k / 38 k / 9.7 k / 1.8 k / 567 | 2.45 M / 526 k / 132 k / 28 k / 8.8 k |
| nodes (non-empty) | 4 487 | 66 110 (39 roots at level 8) |

(Run folders on the SSD: `/Volumes/T7_01/duerrer/v0.2.0_20261105-1019_4096x4096-cache`,
`…/v0.2.0_20261105-1026_whole-world-cache`, each with run.log, bench JSONs and screenshots.)

### Viewer (`viewer/src/main.rs`, `cache.rs`, `shader.wgsl`)

* Quadtree from the level-8 roots down (fan-out 4 above level 3, 1 below); frustum culling per node box;
  screen-space LOD: refine while `cell size × px per block(distance to box) > --px` (same metric as
  `duerer_lod.py`), ±20 % hysteresis. A node is refined only when **all** its children are resident; otherwise it
  is drawn itself and the missing children are requested (priority = projected cell size). Roots load at
  start-up (0.7 MB for the world). Result: never a hole, never an overlap, never a wait.
* Loader threads (6) read + decompress **and create the wgpu buffer** (the device is thread-safe); the render
  thread only swaps finished buffers in. Before that change, `create_buffer_init` of up to 64 MB per frame cost
  up to 10 ms on the render thread. LRU eviction above `--mem-mb` (default 8 GB) of nodes not visited for 60 frames;
  children of a pending split count as visited.
* Bugs found by the benchmark: (1) decoded nodes waiting for an upload slot were requested again → the same
  nodes were decoded over and over (123 GB "uploaded" in a 45 s run at `--px 2`); fixed by marking them queued.
  (2) siblings evicted while waiting for the rest of a split → livelock under memory pressure; fixed as above.
* Reverse-Z infinite projection, camera-relative positions (precision far from the origin), back-face culling
  for opaque geometry (winding is consistent: identical image, GPU time −27 %), cutout alpha test (also glow),
  transparent pass back-to-front per node (water alpha ≥ 0.72), sun + ambient + squared-exponential fog,
  emissive materials full-bright (emission pages, lava self-lit), frame-time graph + status in the window title.

### Measurements (Apple M4 Pro, window 1600×900 pt = 3200×1800 px Retina, `--px 4`, no vsync, scripted flights)

The built-in display runs at 120 Hz (ProMotion) and even with vsync off the compositor paces presents, so frame
intervals snap to 8.3 / 16.7 ms. The real cost per frame is therefore measured separately: GPU time of the scene
pass (timestamp queries, read back without waiting) and CPU work (everything except waiting for the drawable).
"cost > 16.7" counts frames where max(CPU work, GPU) exceeds the 60 fps budget.

Bench segments (`viewer <cache> --bench all [--bench-center x,z]`): **low** 120 blocks up, 60 blocks/s along a
diagonal, 12° down; **high** 320 up, 250 blocks/s, 25° down; **turn** 360° in 8 s at 140 up; **horizon** 700 up,
8° down, 400 blocks/s. All start cold (only roots resident) and stream while flying.

| 4096×4096 cache | fps (mean) | interval p50 / p99 / max | GPU mean / p99 / max | CPU work max | cost > 16.7 ms | draws | tris |
|---|---|---|---|---|---|---|---|
| low | 119.9 | 8.33 / 9.80 / 17.7 | 6.35 / 7.10 / 8.00 | 2.6 | 0 | 619 | 12.6 M |
| high | 120.0 | 8.32 / 10.6 / 12.8 | 5.21 / 7.12 / 7.84 | 3.2 | 0 | 703 | 9.8 M |
| turn | 111.1 | 8.36 / 17.0 / 18.1 | 7.31 / 10.3 / 10.9 | 1.0 | 0 | 614 | 15.0 M |
| horizon | 120.0 | 8.32 / 9.73 / 10.3 | 2.56 / 6.11 / 8.78 | 1.1 | 0 | 697 | 4.2 M |
| **all (6 520 frames)** | **118.7** | 8.33 / 16.2 / 18.1 | 5.33 / 9.67 / 10.9 | 3.2 | **0** | 659 | 10.3 M |

| whole world, around spawn (`--bench-center -240,-144`) | fps | interval p50 / p99 / max | GPU mean / p99 / max | CPU work max | cost > 16.7 ms | draws | tris |
|---|---|---|---|---|---|---|---|
| low | 108.6 | 8.34 / 19.4 / 28.7 | 7.97 / 9.72 / 10.7 | 4.9 | 0 | 3 382 | 15.6 M |
| high | 110.5 | 8.36 / 17.1 / 18.3 | 7.59 / 9.58 / 10.2 | 3.2 | 0 | 3 594 | 14.6 M |
| turn | 89.4 | 8.53 / 19.7 / 21.5 | 9.77 / 12.5 / 12.7 | 5.1 | 0 | 3 528 | 20.1 M |
| horizon | 119.1 | 8.28 / 12.3 / 20.3 | 4.91 / 8.83 / 11.3 | 5.9 | 0 | 3 598 | 8.0 M |
| **all (5 972 frames)** | **108.6** | 8.35 / 19.3 / 28.7 | 7.35 / 11.6 / 12.7 | 5.9 | **0** | 3 510 | 14.0 M |

* No frame over 33 ms in either cache; the interval maxima (18–29 ms) are single missed compositor deadlines,
  never caused by CPU work (max 5.9 ms) or GPU (max 12.7 ms). Resident GPU memory peaked at 6.3 GB (world).
* Before back-face culling (4096, same paths): GPU mean 8.5 ms, max 15.7 ms.
* `--px 2` (4096): GPU-bound, 29 M tris mean, GPU p99 24 ms, 62 fps mean: px 4 is the default.
* Whole world: ~3 500 draw calls because the hierarchy reaches the world edge ~20 k blocks away; fog
  (density 1/6000 blocks) hides the far edge. Start-up: manifest 54 ms, atlas 3 ms, roots 1 ms.
* Comparison with usdview/Storm (v0.1.14, 960 px): first frame 20 s → < 0.1 s; flying 0.12–0.17 s/frame →
  8–12 ms at 3200×1800; tile load 2 s stall → none (background).

### Open points / simplifications (flagged)

* Coarse-level skirts are a heuristic (2 cells below the column top at node borders); thin cracks are still
  possible where a coarse node meets a much lower finer neighbour. Not visible in the screenshots taken.
* Transparent geometry is sorted per node, not per quad (water inside one tile can mis-blend with glass).
* Overlay: frame-time graph + streaming/memory bars drawn by the viewer; numbers are in the window title (no
  font rendering).
* Textures > 16 px (signs with text, banners) are downscaled to 16 px in the atlas.
* Measurement is on the 120 Hz built-in display; on a 60 Hz display all frames would present at 16.7 ms.

## v0.2.1 additions (2026-11-05): Minecraft controls

* Viewer controls follow Minecraft creative flight: captured mouse, horizontal WASD (looking up does not
  climb), Space/Shift vertical, Ctrl or double-tap W sprint (×2, FOV ×1.1), velocity eases towards the
  target (0.2 s horizontal, 0.08 s vertical), wheel scales the fly speed (1–5000 blocks/s, default 10.9).
  F1 HUD, F2 screenshot (no exit), F3 LOD tint. Focus loss releases the mouse.
* No ground / collision mode (always flying, no-clip like spectator). Simpler; flagged.
* Bench unchanged (turn, 4096 cache, 3200×1800): 129.6 fps mean, GPU max 8.5 ms, cost > 16.7 ms: 0.

## v0.3.0 additions (2026-11-05): raster upgrade, glass fix, LOD cross-fade

Requested after v0.2.1: upgrade the rasteriser first (RT later), fix artefacts with two or more glass layers,
make LOD/tile switches less obvious (fade instead of hard switch).

* **Glass artefacts:** cause was the transparent pass: sorted per node only, no back-face culling, plain alpha
  blending → wrong order inside a node and doubled faces. Now weighted blended OIT (order-independent, no
  sorting) and glass back faces culled (water keeps both sides). Simpler than per-quad sorting; trade-off:
  colours of many overlapping layers are an approximation (no exact ordering).
* **LOD cross-fade:** per node a visibility 0..1 and a direction. A node that appears because a parent or child
  was drawn last frame fades in from 0, the replaced node fades out from 1 with the complementary dither mask
  (interleaved gradient noise), in 0.35 s (`--fade`). Nodes that re-enter the view after culling appear
  immediately. Typical flight: 6–14 nodes fading at a time.
* **Deferred lighting:** first version lit in the opaque pass: shadow lookups per overdrawn fragment and no
  hidden-surface removal on Apple GPUs (the pass uses discard) → 20 ms GPU. The G-buffer pass now only writes
  albedo/normal/emission; lighting runs once per pixel.
* **Shadow cost:** 15 M shadow quads per frame at first (more than the view). Fixes: casters at half the view's
  detail (`SHADOW_LOD` 4), minimum cell size of 2 shadow texels per cascade, cascades only re-rendered when
  their box drifted (static world), at most one far cascade per frame.
* **wgpu bug found:** with auto layouts on Metal, bindings must be declared in increasing order, otherwise slots
  are shuffled (shadow map bound to the emission slot; found with `MTL_DEBUG_LAYER=1`). Shadow bindings now
  live in `shadow.wgsl`, appended last.
* GPU timestamps now span the whole frame (shadow pass to tone map); on Apple GPUs consecutive frames overlap,
  so "GPU" can exceed the frame interval (horizon segment). Frame intervals and CPU work are reliable.

Bench (M4 Pro, 3200×1800, 120 Hz display, `/Volumes/T7_01/duerrer/v0.3.0_20261105-1712_raster-upgrade`):

| cache | fx | low | high | turn | horizon | all: fps / p99 / max | > 33 ms |
|---|---|---|---|---|---|---|---|
| 4096 | all | 81.0 | 97.6 | 72.1 | 117.4 | 92.2 / 17.4 / 32.7 ms | 0 |
| 4096 | none | 119.8 | 118.8 | 109.1 | 118.6 | 117.7 / 16.7 / 24.3 ms | 0 |
| whole world (`--bench-center -240,-144`) | all | 60.1 | 59.7 | 59.5 | 103.5 | 69.4 / 20.8 / 42.6 ms | 2 |

Effect cost (4096, turn, GPU before the deferred/drift changes): shadows +10 ms → +3–5 ms after, SSAO +2.8 ms
(12 samples; now 8), bloom +1.4 ms. On the whole world the GPU frame is ~11–13 ms, so the 120 Hz display
quantises to 16.7 ms (60 fps); on a 60 Hz display all segments run at 60.

Open points: block light from torches/lamps (only emissive surfaces + bloom now; light spreading needs light
data in the cache), per-vertex Minecraft-style AO (needs a cache change; SSAO instead), screen-space
reflections on water (sky only), hybrid ray tracing (Metal RT outside wgpu) as the next step.

## v0.3.1 additions (2026-11-05): stable shadows

Asked: is RT implemented (no: v0.3.x is rasterised only, hybrid RT via Metal is still the planned next step), and
shadows pop in and out, some do not appear at all on lower-resolution tiles.

Causes found in v0.3.0:
* casters were selected separately from the view, at a quarter of its detail (`SHADOW_LOD` 4) and at least 2
  shadow texels per cell → small objects (poles, thin walls, tree trunks) had no shadow where the view still
  showed them, and casters switched level at other moments than the view;
* only resident nodes cast, nothing was loaded for shadows → casters behind the camera appeared late;
* a hard switch between cascades (resolution line).

Fixes:
* inside the view, the casters are the view's own draws (same level, same cross-fade: the fade dither is applied
  in shadow-map texels, PCF turns it into a soft blend; the two near cascades redraw while view tiles fade);
  far cascades (c2, c3) take a view tile's resident ancestor only where the tile is finer than 2 shadow texels
  and switch at mid-fade;
* outside the view: own split state with the view's ±20 % hysteresis, threshold 2× the view's; missing
  children are requested at a quarter of the view priority, and the cascade is redrawn once they arrive;
* cascade blending over the last 20 % of each range.

Cost: far cascades at view detail are larger (c2 up to 6.7 M quads on the whole world), so at most one far
cascade is redrawn every 2nd frame. Bench (`/Volumes/T7_01/duerrer/v0.3.1_20261105-1756_stable-shadows`):

| cache | low | high | turn | horizon | all: fps / p99 / max | > 33 ms |
|---|---|---|---|---|---|---|
| 4096 | 82.5 | 95.1 | 74.9 | 117.4 | 92.4 / 17.5 / 34.4 ms | 1 |
| whole world | 60.0 | 59.7 | 58.9 | 103.1 | 69.2 / 21.9 / 33.2 ms | 0 |

Not tested interactively; residual: when a tile switches level outside the view it changes its shadow at the
next cascade redraw without a fade (behind the camera only).

## v0.4.0 (2026-11-06): hybrid LODs – bulk meshes + Gaussian splats (`--lod-splats`)

Made in the main session, based on v0.3.1 (the viewer session keeps v0.2.x/v0.3.x).

**Feasibility (checked first):** OpenUSD 26.x has `UsdVol.ParticleField3DGaussianSplat` (positions
point3f[], orientations quatf[], scales float3[] = standard deviations, opacities float[], radiance SH
degree + coefficients float3[]); also a surflet kernel API. Blender 5.3 imports it as a POINTCLOUD with
`position`, `scale`, `rotation`, `radiance:base` (SH0 rgb + opacity) and draws real Gaussians in EEVEE and
Cycles (test renders). Point clouds must sit under a typed Xform hierarchy: a splat prim below a typeless
prim lost the Y-up→Z-up conversion in Blender, hence `DetailSplats` lives inside the LOD item.

**Design:**
* Detail states (`splat::is_detail`): non-fluid with geometry and (no full side, or any cutout/translucent
  material). Thin walls (panes, bars, fences, walls) included. `LodCtx::new_excluding` treats them as air,
  so coarse cells re-voxelise only the bulk.
* `mesh::mesh_chunk_detail` records every visible full-detail quad of detail states (after culling, before
  greedy merging; chunk-local, resolved tint material).
* `splat::build` per coarse level: groups per cell (+ facing direction at 2-block cells; coarser levels merge
  all directions = volumetric, ~3x fewer splats than the prototype at level 2), area-weighted moment matching
  (rectangle second moment (u u^T + v v^T)/12), cyclic Jacobi eigen decomposition -> rotation (right-handed,
  axes sorted by extent) + scales (thin axis >= 0.03 cell, others >= 0.08), opacity = sum(A coverage) /
  (2 pi s1 s2) clamped 0.02-0.99, colour = coverage-weighted texel average x (0.45 + 0.65 mean |n.sun|)
  with the `lights.usda` sun. `Material::coverage` = visible-texel share (cutout) or mean alpha (translucent).
* USD: `.../Lod/lodN/DetailSplats` with SH degree 0 (c = (rgb - 0.5)/SH0) + per-point `primvars:displayColor`.

**Test (256x256 around the glass towers, `export/v0.4.0_*_glass-tower-splats/`):** 0.90 s, 55.6 MB (v0.1.14
mesh-only: 47.9 MB); UsdValidation 0 errors. Level 1/2/3: bulk 94k/23k/4.9k quads + 119k/13.4k/4.4k splats
(mesh-only 111k/27k/6.4k quads). Detail = 305k of 684k full-detail quads here (mostly leaves). Blender 5.3
EEVEE renders (`v040_compare.png`): the glass tower keeps its banding and grid, glass walkways stay
see-through, trees keep separate canopies instead of leaf cubes.

**Prototype:** `tools/splat_proto.py` (Python, pxr + numpy), the first version on exported USD, kept for
reference.

**Open / simplifications (flagged):**
* Baked lighting: splats carry radiance; with another sun or a night scene they no longer match the meshes.
* Glass reads slightly milky; per-kind opacity tuning not done.
* Level 1 (2-block cells) keeps per-direction groups: 119k splats, more than its bulk quads.
* `--lod-splats` is refused together with `--viewer-cache` until the viewer has a splat pass.
* Storm (usdview) converts particle fields to points; not checked visually. hdCycles in usdview has no splats.
* The overview (merged lod3 per tile) is still mesh-only.

## v0.4.2 (2026-11-06): trunks and other dropped solids as splats, larger splats

Based on v0.4.0 (v0.4.1 is the viewer session's splat pass, also based on v0.4.0; merge both later).

* **Dropped solids:** the coarse classifier drops a cell when its solid blocks fill < 3/8 of it and do not
  cover half of a side (wall rule) – thin trunks, poles, pillars, lamp posts, single blocks vanished at
  coarse levels (or, when the wall rule kept them, became 2–8-block-wide columns). `Coarse::dropped` marks
  such cells, `lod::mesh_chunk_lod_dropped` returns their origins, and `mesh_chunk_detail` now also returns
  the visible full-detail quads of non-detail blocks with block positions (`mesh::SolidQuads`). Per level,
  the splat input = detail quads + solid quads in dropped cells. Geometry rule instead of block names: log
  walls of buildings still fill their cells and stay mesh; nothing is both mesh and splat.
* **Larger splats:** a Gaussian with the moment-matched standard deviation looks smaller than the face patch
  it stands for (it fades out), so canopies looked blotchy. The two largest axes are now enlarged
  (`GROW_FLAT` 1.5 for flat splats with thin axis < 0.35 x middle, `GROW_VOLUME` 1.2 otherwise) and the
  opacity is computed after that, so the integrated coverage stays equal to the covered area (unit test).
* Test area (`export/v0.4.2_20261106-2002_glass-tower-splats/`): splats per level 136k / 18.4k / 5.6k
  (v0.4.0: 119k / 13.4k / 4.4k; the difference is dropped solids), same bulk quads, 57.2 MB, export 1.85 s
  (v0.4.0: 0.9 s; the per-level quad selection clones the detail list – fine for now), verify PASS.
  Blender 5.3 EEVEE (`compare.png`, `compare_trees.png`): closed canopies at level 2, thin white columns
  that v0.4.0 turned into cubes appear as splats, level 1 is close to full detail.
* 57 tests (new: `thin_trunk_cells_are_reported_as_dropped`).

Open: baked lighting; glass slightly milky; level 1 has more splats than bulk quads; at level 2/3 thin
structures become soft puffs (one Gaussian per 4/8-block cell).

## v0.4.1 additions (2026-11-06): splats in the viewer cache and viewer

Made in the viewer session from v0.4.0 (requested by the main session); v0.4.2 (main session) changed
`splat::build` in parallel, so `src/splat.rs` / `src/vcache.rs` / `src/export.rs` here must be merged into v0.4.x.

**Cache** (`--lod-splats` with `--viewer-cache`/`--cache-only`, the refusal in main.rs is lifted):
* blobs of levels 1..8 carry `ns` splats after their quads (44 bytes: f32x3 position, snorm16x4 quaternion,
  f32x3 sd, u8x4 albedo+opacity, u8x8 facing weights); manifest rows get a 12th column `ns` only when > 0.
  Without `--lod-splats` the cache has the same nodes, quad counts and 11 columns as v0.4.0 (checked on a
  512×512 area; material order differs between runs in v0.4.0 already).
* `Splats` gained `albedo` (unlit) and `dirw` (area share facing ±x/±y/±z, from the quad normals) next to the
  baked `color` (USD unchanged).
* coarse levels: `splat::Moments` (weight = covered area = opacity·2π·s0·s1, first/second moments relative to
  the cell corner, shifted exactly when cells merge); `splat::cluster` keeps up to 8 Gaussians per cell and
  merges only while the merged opacity stays ≥ 0.3. First version merged everything per cell: 256-block cells
  gave Gaussians ~70 blocks wide with the 0.02 opacity floor, i.e. faint veils (fixed before measuring).
* 512×512 test: splats per level 1–8 = 309k / 34k / 12k / 5.2k / 2.7k / 0.9k / 148 / 54; cache 91 MB vs 88 MB.
  1024×1024: 1.03 M / 118k / 43k / 19k / 9.6k / 3.1k / 563 / 178 splats; 301 MB vs 291 MB; export 7.9 s vs 6.9 s.

**Viewer:** splat pipeline in the OIT pass (EWA: Σ2 = J Σ3 Jᵀ with the Jacobian of the projection at the
centre + 0.3 px², 4-vertex strip over 3σ, Gaussian falloff in the fragment), lit per splat in the vertex
shader (sun from the facing weights × shadow map at the centre, ambient per direction, fog), cross-fade
dither like the meshes; splats are alpha-tested (≥ 0.35) into the shadow maps.

**Bugs found on the way (also in v0.3.1):**
* far shadow cascades were only redrawn when the camera moved; drawn at startup while the coarsest tiles were
  still fading out, they kept that shadow (a 256-block cube over the glass tower darkened the whole area until
  the camera moved). Now a far cascade is redrawn once the view's transitions inside it have settled.
* scripted runs (`--screenshot`, `--bench`) took keyboard/mouse input (typing elsewhere moved the camera or the
  sun); they now ignore input.

**Check (screenshots in `export/v0.4.1_20261106-1949_glass-512-*-cache/`):** far view (`far.png`) with and without
splats nearly identical; forced coarse levels (`mid_px40.png`, `--px 40`): with splats the glass tower stays a
banded see-through tower and the glass walkways stay glass, trees keep their canopies; without splats the
tower becomes white blocks. Splats line up with the meshes.

**Bench (1024×1024 around the glass towers, `export/v0.4.1_20261106-2002_1024-*-cache/`, 3200×1800):** the
machine was busy (load 8–13, a Chrome GPU process, storage management on a 99 % full disk), so absolute
numbers are low and noisy; second run each:

| cache | low | high | turn | horizon | all | splats drawn per frame |
|---|---|---|---|---|---|---|
| without splats | 51.6 | 56.0 | 46.0 | 87.5 | 59.8 fps | 0 |
| with splats | 56.0 | 63.3 | 52.2 | 87.2 | 64.2 fps | 0.03–0.09 M |

Splats cost nothing measurable here (bulk meshes have ~10 % fewer quads). **Not done:** 4096 and whole-world
benchmarks: the external SSD (`/Volumes/T7_01`) was not mounted and the internal disk has 13 GB free (the
4096 cache with splats needs ~5 GB plus the comparison cache) – rerun with the SSD on a quiet machine:
`bin/duerer export ../../exampleworld/bestes_proejct_02 --region=-2304,-2176,1791,1919 --cache-only --lod-splats --out <run>/stage`,
then `bin/viewer <run>/stage --bench all`.

Debug switches: `DV_NO_SPLATS=1`, `DV_NO_SPLAT_SHADOW=1`, `DV_DEBUG=1` (fade and shadow-cascade counts).
Open: splats are sorted only by OIT weights (no per-node sort); splat lighting is per splat (flat), no SSAO.

## v0.4.3 (2026-11-06): merge of v0.4.1 (viewer splats) and v0.4.2 (splat generator)

Made in the viewer session: v0.4.2 + the v0.4.1 changes (viewer/, vcache.rs, main.rs taken over; export.rs and
splat.rs patched, no conflicts). Coarse levels 4–8 merge the per-level splats of level 3, so the dropped-solid
splats of v0.4.2 (trunks, poles, single blocks) and the grown splats reach the viewer cache automatically.
`moment_merge_matches_direct_build` now tests the moment maths with hand-made Gaussians (build() grows
splats since v0.4.2, so a merge of grown halves no longer equals one grown build). 59 tests.

1024×1024 (`export/v0.4.3_20261106-2011_1024-splats-cache/`): splats per level 1–8 = 1.28 M / 176k / 55k / 18k /
6.9k / 1.8k / 276 / 86 (v0.4.1: 1.03 M / 118k / 43k / 19k / 9.6k / 3.1k / 563 / 178; larger splats merge more
at the coarse levels); cache 307 MB, export 8.1 s. Forced coarse view (`mid_px40.png`): spires and thin
pillars of the towers now survive as splats, glass walkways slightly hazier (larger splats). Not benchmarked:
load average ~30 during the run, SSD still offline.

### v0.4.3: 4096×4096 measured (internal disk, `export/v0.4.3_20261106-2035_4096-{splats,nosplats}-cache/`)

Export 4096×4096 with `--lod-splats`: 94 s, 4.5 GB, peak 2.7 GB (without: 83 s, 4.3 GB). Splats per level 1–8:
24.2 M / 2.76 M / 840k / 252k / 94k / 27k / 4.6k / 1.2k; bulk quads level 1–3: 21.6 M / 5.1 M / 1.1 M (without
splats 25.7 M / 6.0 M / 1.35 M). Level 1 has more splats than quads: `build` keeps separate per-direction groups
at 2-block cells (flagged in v0.4.0).

The machine was busy during all runs (load 5–20; a Chrome tab using the GPU, storage management), so absolute
numbers are far below the quiet v0.3.1 run (92 fps on the same area). Runs alternated, so the ratio holds:

| run | cache | low | high | turn | horizon | all | splats per frame |
|---|---|---|---|---|---|---|---|
| 1/2 | without splats | 29 | 33 | 25 | 78 | 40 fps | 0 |
| 1/2 | with splats | 21 | 20 | 17 | 45 | 26 fps | 1.5–2.5 M |
| 3 (optimised) | without splats | 33.7 | 38.9 | 31.5 | 86.6 | 46.3 fps | 0 |
| 3 (optimised) | with splats | 25.7 | 25.6 | 20.1 | 60.4 | 32.4 fps | 1.0–2.5 M (mean 1.57 M) |

Isolated (horizon, same cache): splats drawn in the view cost ~8 ms GPU for 0.85 M splats, their shadow-map
pass ~1 ms. Optimisations in the viewer: splat lighting with one shadow tap instead of 3×3 PCF (it runs per
vertex, 4 per splat), quads at 2.5σ instead of 3σ, sub-pixel splats dropped → ~6 ms. Screenshots
(`tower_far.png`) of both caches are nearly identical; splats line up with the meshes.

**Verdict:** splats currently cost ~30 % frame time on the 4096 area; on a quiet machine that is roughly
92 → ~60–65 fps (estimate, not measured). The main lever is the splat count at level 1 (24 M, 1.5–2.5 M
drawn per frame): merging all directions at level 1 too (as the coarser levels do) or a larger cell would cut
it ~3×; that is the generator (`splat::build`, main session). Whole world not exported (61 GB+, SSD offline).

## v0.5.0 (2026-11-06): resource-pack PBR (LabPBR), tested with Vanilla Mashup

Based on v0.4.2. Test pack: *Vanilla Mashup 1.5* (Modrinth profiles 1.21.8 and 1.26.1; 25 MB, 12 446 files,
pack format 65–75, 2 468 `_n` and 3 771 `_s` maps, OptiFine CTM folders). Albedo/models from packs already
worked (`--resourcepack`); the pack adds models (765k vs 685k full-detail quads in the test area).

**Format detection (measured, not assumed):** `_s` of iron/gold/copper G = 255/238/255 (metal ≥ 230), stone
R = 86, glass R = 251, leaves B = 172 (subsurface), glowstone A 205–252, sea lantern A 35–250 → LabPBR.
Normal Y convention: over 405 `_n` textures the green channel correlates with the height map's slope like
DirectX (median corr(ny, +dh/drow) = −0.39, X +0.37), so Y is flipped for USD/Blender (OpenGL).

**Implementation:** `Materials::load_opt` loads `<base tex>_n` / `_s` (missing = normal, not recorded),
resized to the albedo, animated strips cropped to frame 0. `labpbr_normal`, `labpbr_orm`, `labpbr_emission`
(textures.rs, unit-tested) write `<mat>_n.png` / `<mat>_orm.png` / `<mat>_emit.png` (texture scale applied).
Emission: light blocks keep their strength (light level / 15 × `--light-strength`, small-area boost) with the
pack's mask; other blocks with pack emission get `--pbr-emission` (default 1). Material fields `normal_map`,
`orm_map`; UsdPreviewSurface + Cycles network wired (see README).

**Test (`export/v0.5.0_20261106-2013_vanilla-mashup-pbr/`, 256×256 glass towers):** vanilla 0.60 s / Mashup
0.61 s / Mashup + PBR 0.66 s; 294 normal and 316 specular maps used, 31 emissive materials (12 without PBR).
verify PASS. Blender 5.3 imports the maps (Principled + Normal Map + Separate Color nodes).
Normal orientation verified: a quad per texture lit from +U and +V (Cycles), shading divided by a top-lit
render, correlated with the pack's normals: cobblestone +0.99/+0.99, bricks +0.88/+0.94, stone_bricks
+0.77/+0.87 (a wrong Y convention would give a negative +V value). Polished quartz renders nearly mirror-like
(smoothness 233 → roughness 0.008): intended by the pack, looks grey under a dim sky.

**Open / flagged:** hdCycles visual check inconclusive (the usdrecord test camera rendered black with and
without PBR; the network loads without errors). Not used: height/parallax, subsurface, non-metal F0, CTM,
PBR in the viewer cache. `world_cycles.usda` validation lists `cycles_*` ids as unknown (as always).

## v0.5.1 (2026-11-07): merge, housekeeping, first GitHub release

* Merge of v0.5.0 (resource-pack PBR, main session) and v0.4.3 (splats in the viewer + v0.4.2 splat changes, viewer
  session): three-way merge with v0.4.2 as common base; code merged without conflicts, only versions and docs.
  `--lod-splats` works with `--viewer-cache` again (v0.4.3 lifted the refusal).
* Housekeeping: 0 compiler and 0 clippy warnings in both crates (test-only helpers behind `#[cfg(test)]`, unused
  fields removed, house-style lints allowed at crate level with a reason), `cargo fmt` with `rustfmt.toml`
  (max_width 180), doc-list fixes, stray `*.orig` patch files removed, README build command fixed
  (`cargo build --workspace`; plain `cargo build` builds only the exporter), viewer `--look` convention documented.
* Tests: 62 unit/real-world tests pass. Exports of the 256×256 test area (`export/v0.5.1_20261107-1604_*`):
  plain (verify PASS) and all features together (`--lod-splats --viewer-cache --resourcepack <Vanilla Mashup>`:
  0.78 s, 294/316 PBR maps, splats 136k/18k/5.6k + coarse levels, verify PASS, 0 UsdValidation errors);
  `viewer --screenshot` of that cache renders the area with the pack's textures and the splat levels.
* Git: the repository (github.com/GermanCGArtist/Duerer) holds one commit per version folder (tags vX.Y.Z), with
  the parallel lines as real branches and merges (v0.4.1 ∥ v0.4.2 → v0.4.3; v0.5.0 ∥ v0.4.3 → v0.5.1).
