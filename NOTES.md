# Dürer v0.1.0 – Notes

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
