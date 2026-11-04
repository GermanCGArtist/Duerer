# Dürer changelog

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
