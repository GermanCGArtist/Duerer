# Dürer changelog

## v0.6.0 (2026-12-05)

* **Cross-platform & Rust Edition 2024:** compiles natively on Windows, macOS, and Linux (`Cargo.toml`
  + `viewer/Cargo.toml` bumped to `0.6.0`, edition `2024`; Windows `peak_rss_bytes()` via `GetProcessMemoryInfo`,
  cross-platform `read_exact_at` in `viewer/src/cache.rs`, static CRT `+crt-static` on Windows).
* **Library crate (`src/lib.rs`) & JSON CLI:** exposes all 22 `duerer` modules as a library; adds `--json`
  machine-readable output on `duerer info` and `duerer export`.
* **Launcher discovery (`src/world.rs`):** auto-detects client jars across ModsUndBots, Official Minecraft,
  Modrinth, and PrismLauncher with fallback to `26.3`, `26.1.2`, `26.1.1`, `1.21.8`, `1.21.4`.
* **Incremental exports (`--incremental`, `src/incremental.rs`):** caches per-chunk `(LastUpdate, InhabitedTime, data_hash)`
  and options fingerprint in `duerer_incremental.json` to skip unchanged chunks and clean LOD tiles.
* **Direct `.litematic` export & MC 26.3+ audit (`src/litematic.rs`):** parses Litematica `.litematic` schematics
  (including negative `Size` axes, spanning bit-packed `BlockStates`, `TileEntities`) via `duerer export` /
  `duerer export-litematic` through the full USD, MaterialX, LOD, splat, and viewer-cache pipeline.
* **MaterialX, `UsdLux` lights & pipeline metadata (`src/usd.rs`):** emits `materials_mtlx.usda` + `world_mtlx.usda`
  (`--no-materialx` to skip), optional `--usd-lights` `UsdLuxSphereLight` prims in `lights.usda`, and structured
  `customLayerData` (`duererVersion`, `mcVersion`, `dataVersion`, `dimension`, `sourceKind`, `stageCompatible`).
* **Splat LOD optimization (`src/splat.rs`):** merges all facing directions at level 1 (~3× fewer level-1 splats)
  and calibrates translucent glass/pane opacity to reduce milky appearance.
* **Block-model & block-entity fidelity:** implements `uvlock: true` UV counter-rotation, deterministic
  position-seeded weighted random variants, and geometry/text for hanging signs (ceiling/wall + chains),
  decorated pots, bells, conduits, and lectern/enchanting books.
* **Viewer `wgpu 24` + `egui 0.31` + LabPBR (`viewer/`):** upgraded to `wgpu 24`, added toggleable `egui` HUD &
  Inspector (`F1` / `Tab`), wired `<cache>/atlas_pbr.bin` (24-byte `DVAT` header, `manifest.json` v2) into deferred
  normal-mapped + Cook-Torrance GGX shading (`F8` / `--no-pbr`), and added `--version`.
* **Cross-platform tooling, CI & dependency packaging:** added `tools/run_test.py`, `tools/usdview_lod.py`,
  `tools/requirements.txt`, cross-platform Blender 5.x detection in `tools/blender_render.py`,
  `scripts/package_release.py` (bundles binaries, runtime deps, tools, `ThirdParty/THIRD_PARTY_LICENSES.txt`,
  `manifest.json`, and `--verify`), plus `.github/workflows/ci.yml` and `.github/workflows/release.yml`.
* **Tests:** 76 workspace tests passing (`74` in `duerer`, `2` in `viewer`).

## v0.5.1 (2026-11-07)

* Merge of v0.5.0 (resource-pack PBR) and v0.4.3 (Gaussian splats in the real-time viewer): all features work
  together (`--lod-splats --viewer-cache --resourcepack …`).
* Housekeeping: no compiler or clippy warnings, `cargo fmt` (`rustfmt.toml`), test-only helpers gated, build
  instructions fixed (`cargo build --workspace`), viewer camera convention documented. 62 tests.
* First release on GitHub (one commit and tag per version).

## v0.5.0 (2026-11-06)

* Resource-pack PBR (LabPBR `_n` / `_s`): tangent-space normal maps (DirectX → OpenGL), occlusion /
  roughness / metallic textures and emission, wired into UsdPreviewSurface and the native Cycles network.
  `--no-pbr`, `--pbr-emission K`. Tested with Vanilla Mashup 1.5; normal orientation verified by rendering.
  Based on v0.4.2. 60 tests.

## v0.4.3 (2026-11-06)

* Merge of v0.4.1 (viewer cache + viewer draw `--lod-splats`) and v0.4.2 (dropped solids as splats, grown
  splats). 1024×1024: 1.28 M / 176k / 55k splats at levels 1–3. 59 tests.
* Viewer: cheaper splats (1-tap shadow, 2.5σ quads, sub-pixel cull). 4096×4096 (busy machine, alternating
  runs): 32.4 fps with splats vs 46.3 without (1.6 M splats per frame, level 1 has 24 M); whole world not
  measured (SSD offline).

## v0.4.2 (2026-11-06)

* Splat LODs also cover solid blocks the coarse mesh drops (thin trunks, poles, pillars, single blocks),
  chosen by geometry (cells below the fill/wall thresholds), so log walls stay mesh.
* Splats enlarged (1.5× flat, 1.2× volumetric) with opacity keeping the covered area: fewer holes in
  canopies. Test area: 136k / 18k / 5.6k splats per level. 57 tests. Based on v0.4.0 (v0.4.1 = viewer).

## v0.4.1 (2026-11-06)

* Viewer cache + viewer draw the `--lod-splats` detail: `--lod-splats` now works with `--viewer-cache` /
  `--cache-only`. Splats per tile for levels 1–3, merged by moment matching (clustered, ≤ 8 per cell) for
  levels 4–8; stored unlit (albedo + facing weights) and lit by the viewer's sun, shadows and fog; EWA ellipses
  in the OIT pass, cross-faded, casting shadows. Without `--lod-splats` the cache is unchanged.
* Fix (viewer, also in v0.3.1): far shadow cascades kept a stale shadow from startup until the camera moved.
  Scripted runs ignore keyboard/mouse.
* 1024×1024 (busy machine): 64.2 fps with splats vs 59.8 without; 4096 / whole world not measured (SSD offline).
  58 tests. Based on v0.4.0; splat.rs/vcache.rs need merging with v0.4.2.

## v0.4.0 (2026-11-06)

* `--lod-splats`: hybrid LODs. Coarse levels re-voxelise only the bulk; leaves, plants, glass, panes, fences,
  torches … become Gaussian splats (`DetailSplats`, `ParticleField3DGaussianSplat`) inside each coarse LOD
  item, built from the full-detail quads by moment matching (colour, coverage opacity, baked sun).
  Renders in Blender 5.3 (EEVEE, Cycles). Test area: level 2 = 23k quads + 13k splats.
* `tools/lod_level_flat.py` (one LOD level everywhere, flattened, for Blender), `tools/splat_proto.py`.
* Materials record alpha coverage. 56 tests (4 new for splats). Not combinable with `--viewer-cache` yet.

## v0.3.1 (2026-11-05)

* Stable shadows: casters inside the view are the view's own tiles (same detail, cross-faded), casters outside
  the view keep hysteresis and are streamed in (cascade redrawn when they arrive), cascades blend into each
  other. Fixes shadows popping and missing on lower-detail tiles.
* 4096×4096: 92 fps mean; whole world 58.9–103 fps per segment, no frame > 33.2 ms.

## v0.3.0 (2026-11-05)

* Viewer rendering upgrade: deferred lighting, cascaded sun shadows (4 × 2048², re-rendered only when they
  drift), SSAO, sky with sun, fog towards the sky colour, bloom, ACES tone mapping; water with waves, Fresnel
  reflection and sun glint.
* Glass with several layers: weighted blended order-independent transparency + back-face culling (was: sorted
  per node, wrong order and doubled faces inside a node).
* LOD switches cross-fade (dithered, 0.35 s, `--fade`) instead of popping.
* Keys F4 / F6 / F7 toggle shadows / SSAO / bloom, [ ] move the sun; flags `--exposure`, `--sun`, `--no-fx`, `--fx`.
* 4096×4096: 92 fps mean, no frame > 33 ms; whole world 59.5–103 fps per segment (GPU ~12 ms, 120 Hz display).

## v0.2.1 (2026-11-05)

* Viewer: Minecraft creative-flight controls (captured mouse, horizontal WASD, Space/Shift up/down,
  Ctrl / double-tap W sprint with FOV kick, gliding velocity, wheel = fly speed), F1 HUD, F2 screenshot,
  F3 LOD tint. No collision (always flying).

## v0.2.0 (2026-11-05)

* New **real-time viewer** (`viewer/` crate, Rust + wgpu/Metal + winit; `cargo run --release -p viewer -- <cache>`):
  quadtree LOD (screen-space, hysteresis, refine only when all children are resident), frustum culling,
  background loader threads that also create the GPU buffers, LRU eviction, texture atlas with per-tile mips,
  cutout, sorted transparent pass, emission, fog, fly camera, frame-time graph, `--bench` / `--screenshot`.
* Exporter: `--viewer-cache` (next to the USD export) and `--cache-only`: GPU-ready LZ4 blobs per tile and level,
  plus coarse levels 4–8 (256–4096-block nodes, 16–256-block cells) re-voxelised from the lod3 cells.
* 4096×4096: cache in 59 s (4.3 GB), 118.7 fps mean at 3200×1800, GPU ≤ 10.9 ms, no frame costs > 16.7 ms.
  Whole overworld: cache in 13.3 min (61 GB, peak 3.7 GB), 108.6 fps mean, ~3 500 draws, GPU ≤ 12.7 ms,
  no frame costs > 16.7 ms (usdview/Storm v0.1.14: 0.12–0.17 s per frame, 20 s first frame).
* 52 tests (2 new for the coarse re-voxelisation).

## v0.1.14 (2026-11-05)

* LOD exports write one USDC layer per 8×8-chunk tile (`chunks/r.X.Z/t.X.Z.usdc`), one payload per tile:
  64× fewer files (exFAT / external disks), 4096×4096 export 84 s instead of 132 s.
* Static LOD selection moved from `lod_selection.usda` into the region layers.
* usdview plugin streams tile prims. `run_test.sh` honours `DUERER_EXPORT_ROOT`.
* Whole overworld exported: 907 449 chunks, 1.63 bn faces, 127 GB, 18 min, peak 5 GB; opens unloaded in
  7 s, first frame 20 s, flying 0.12–0.17 s/frame, tile loads ~2 s (overview mesh count is the limit).

## v0.1.13 (2026-11-05)

* Shared materials in LOD exports: meshes inherit `/World/Materials/_bind_<mat>` (binding class) instead
  of per-chunk material copies: 82 instead of 324 prims per chunk, 2 065 instead of ~46 k Hydra materials.
* Streaming without stalls: chunks load only while the camera rests (one tile per tick), far tiles are
  hidden instead of unloaded (unload above 3× budget). Flight over 960 blocks: frames 0.05–0.08 s
  (v0.1.12: 2–9 s, up to 67 s after a tile change).

## v0.1.12 (2026-11-05)

* LOD exports stream: every chunk is a payload under `/World/Regions/r_X_Z/c_X_Z`; an always-loaded
  overview (coarsest level merged per 8×8-chunk tile) under `/World/Overview/r_X_Z` (authored invisible).
* Chunk/overview meshes bind to local `Looks` materials inheriting `/World/Materials/<mat>` (bindings
  across payload boundaries are dropped by USD).
* usdview plugin loads tiles around the camera (chunk budget menu), hides their overview tiles; launcher
  opens `--unloaded` in Storm and starts Live LOD. 4096×4096: open 1.5 s, first image 4.7 s.
* `run_test.sh --no-verify`. 50 tests.

## v0.1.11 (2026-11-05)

* Sky texture on the DomeLight (Storm no longer warns every frame).
* Vertices are only shared between faces with the same normal: correct shading in renderers that
  compute smooth normals.
* Screen-space LOD switching in the usdview plugin (max projected cell size, default 3 px, with
  hysteresis) to avoid visible popping; `lod_select.py --pixels`.
* Chunk `customData` `yMin`/`yMax` for fast LOD bounds. 49 tests.
* usdview launcher sets `OCIO` to Blender's config, so Cycles finds the `sRGB` colourspace (textures were
  read as linear).

## v0.1.10 (2026-11-05)

* **Cycles in usdview:** GPU (Metal) via the launcher; native Cycles materials (pixel-sharp textures,
  real cutouts, working emission) in `materials_cycles.usda`; sun + sky in `lights.usda`;
  `world_cycles.usda` combines them. Cycles presets in the Dürer LOD menu.
* **LOD:** one-block walls and panes are kept; water keeps its real level (no seams between levels);
  border faces close cracks between chunks at different levels. 48 tests.

## v0.1.9 (2026-11-04)

* **LODs use the OpenUSD UsdLod schema** (LOD root + item children + `LODDistanceHeuristic` per chunk)
  instead of variant sets. Non-default items are invisible, so LOD-unaware tools show one level.
* **Live, camera-based LOD switching in usdview** via a plugin (`tools/usdview_lod.sh`, menu Dürer LOD),
  because Hydra does not evaluate UsdLod yet. `tools/lod_select.py` does the same for a fixed camera.
* Default LOD distances raised to 256 / 512 / 1024 blocks.
* Faster LOD build (sky fast path, no allocations): full region 3.2 s → ~1.9 s with `--lod`.
* Fix: LOD output was not deterministic in v0.1.8 (tie-break by state id); now byte-identical across runs.
* `tools/usdview_lod.sh` also loads the Cycles Hydra delegate when the oneTBB USD + Cycles build exist.

## v0.1.8 (2026-11-04)

* **LODs** (`--lod`): per-chunk USD variant set `lod` with full / 2× / 4× / 8× re-voxelised meshes (real
  textures, culled, greedy, clamped to the box) and a distance-based `lod_selection.usda` sublayer
  (`--lod-center`, `--lod-distances`). Full region near spawn: 2.11 M → 0.70 M polygons in Blender.
* Chunk writers (text and direct data) support variant sets; unchanged output without `--lod`. 46 tests.

## v0.1.7 (2026-11-04)

* **Faster USDC writing:** chunk layers are authored directly as openusd SdfData (no USDA text +
  parse), encoded in memory and written with one syscall; FxHash for the vertex/greedy maps.
  Full region: 2.36 s → 1.43 s on 14 threads, 8.87 s → 5.23 s on 1 thread.
* Output is value-identical to v0.1.6 (pxr comparison of the full region: 0 differences).
* New dependency: `rustc-hash`. 44 tests.

## v0.1.6 (2026-11-04)

* **Emissive block lights:** vanilla light levels for ~40 light-emitting blocks (state-aware), emissive
  materials via a masked `_emit.png` plus UsdUVTexture `scale` (works in Blender 5.3). Only the glowing
  part emits (torch flame, lantern window, furnace front, jack o'lantern face); small sources are
  boosted. Lava emits too.
* New `--light-strength K` (default 4) and `--no-emission`.
* `blender_render.py`: `night=` and `exposure=` options. 43 tests.

## v0.1.5 (2026-11-04)

* **Sign text** from block-entity NBT: Minecraft bitmap font (incl. umlauts and ©), the game's layout and colours,
  back sides, glowing text as an emissive material.
* **Banner patterns** from NBT: all layers with their dye colours composited onto the flag.
* Fix: very long layer-stack material names (many banner patterns) exceeded the filename limit;
  they are now shortened with a hash.
* `blender_render.py`: `lamp=W` for enclosed interiors. 42 tests.

## v0.1.4 (2026-11-04)

* **Fix: glass, stained glass, panes and redstone dust had no geometry.** 26.x model JSON uses
  `{"sprite": …, "force_translucent": true}` texture entries; they are read now.
* Coincident-face culling: touching faces with identical footprints cancel when the neighbour's face is
  opaque or both blocks are the same type (no more joint lines inside pane facades).
* **Biome tints** for grass, foliage, dry foliage and water from the chunk biome data, the jar's biome
  JSON and colormaps, with 5×5 blending (`--biome-blend`, `--tint-step`, `--no-biome-tint`). Fixed tints
  for spruce/birch leaves, lily pad, redstone dust (power), stems (age).
* **Block entities**: chests (all kinds, double), signs, beds, shulker boxes, heads, banners, built from
  the game's entity models and textures. Text, patterns and skins are TODO.
* `materials.usda` is sorted, so the full output is identical regardless of thread count.
* `blender_render.py`: close-up camera option, more transparent bounces. 36 tests.

## v0.1.3 (2026-11-04)

* **Greedy meshing** (new default, `--no-greedy` to disable): coplanar full block faces with the
  same material and UV orientation merge into rectangles per chunk; textures tile via repeat UVs.
  Full region 4.77 M → 1.81 M faces, 106 → 68 MB; renders unchanged (pixel diff 0.11/255).
* Water surfaces merge as well; partial faces, plants and tilted faces stay per block.
* New `tools/compare_area.py` (area per material and direction, greedy == non-greedy).
* 4 new unit tests (texel-exact merging for all directions × rotations, L-shapes, rejection rules,
  16×16 floor → 6 quads). 29 tests total. numpy and pillow added to the project venv.

## v0.1.2 (2026-11-04)

* **USDC chunk layers** (new default, `--format usdc|usda`): written with the pure-Rust `openusd`
  crate 0.8 (crate version 0.12.0). Full region 297 MB → 106 MB; pxr opens and reads it 4.6× faster.
  Export is slower (1.08 s → 1.87 s per region on 14 threads) because of the text round trip.
* Root, region and material layers stay USDA.
* New `tools/compare_stages.py`: USDA and USDC exports of the same area are value-identical.
* `tools/blender_render.py` reports Blender's import time; stats key `usda_bytes` → `layer_bytes`.

## v0.1.1 (2026-11-04)

* **Closed edges** (new default): `--region` exports are capped with cross-section side walls
  and a floor; water gets side walls. The cave flood fill seeds at the export boundary, so caves
  cut by a wall stay visible. `--open-edges` keeps the v0.1.0 behaviour.
* **Water**: default opacity 0.6 → 0.85, roughness 0.05. Blender 5.x maps opacity to
  transmission, and higher transmission rendered the water almost black. New `--water-opacity`.
* Found: Blender 5.3's USD importer ignores MaterialX networks (only UsdPreviewSurface).
* 3 new unit tests (closed edges, edge seeding, closed water). 25 tests total.

## v0.1.0 (2026-11-04)

First iteration (M0 + M1, first look at M2).

* Own NBT reader and Anvil region reader (zlib/gzip/none/LZ4, external `.mcc`), 1.18+ sections
  with palette and packed block states, variable world height.
* Supports the new 26.x world layout `dimensions/<ns>/<id>/region` and the classic layout.
* Block models from the client jar or resource packs: blockstate variants and multipart, element
  rotation, variant rotation, UV rotation, tint, overlay compositing (grass side).
* Face culling against opaque neighbours across chunk and region borders (1-chunk halo), same-block
  culling for glass-like blocks, cave culling via flood fill from the sky.
* USDA output: root stage → region layers → chunk layers (references), one mesh per material
  per chunk, UsdPreviewSurface materials (opaque / cutout / translucent / water / lava), textures
  written next to the stage. Y-up, metersPerUnit 1.
* Flat-colour fallback when no assets are available.
* Tools: `run_test.sh`, `verify_usd.py` (usdchecker + bbox), `blender_render.py` (headless Cycles).
* Tested on `bestes_proejct_02`: 4×4 chunks, 16×16 chunks across a region border, and a full
  region (1024 chunks, 4.2 M faces, 1.2 s with 14 threads).
