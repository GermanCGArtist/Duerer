//! Export pipeline: tiles (one per region) → load → bake states → flood → mesh → USDA.

use crate::anvil::{self, ChunkColumn, RegionFile};
use crate::assets::Assets;
use crate::mesh::{Clip, Tile, TintCtx, collect_tints};
use crate::model::{Baked, Baker};
use crate::registry::Registry;
use crate::textures::Materials;
use crate::usd;
use crate::world;
use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

pub struct Options {
    pub world: PathBuf,
    pub out: PathBuf,
    pub resourcepacks: Vec<PathBuf>,
    pub client_jar: Option<PathBuf>,
    pub no_textures: bool,
    pub region: Option<Clip>,
    pub dimension: String,
    pub cave_cull: bool,
    pub seed_walls: bool,
    /// Cap the export box with side walls and a floor (only with --region).
    pub closed_edges: bool,
    pub water_opacity: f32,
    pub format: usd::LayerFormat,
    pub greedy: bool,
    pub biome_tint: bool,
    pub biome_blend: i32,
    pub tint_step: u8,
    pub light_strength: f32,
    pub emission: bool,
    /// Write LOD variants (lod1/2/3 = 2x/4x/8x) and a distance-based selection layer.
    pub lod: bool,
    pub lod_center: Option<(i32, i32)>,
    pub lod_distances: [f32; 3],
    pub texture_scale: u32,
    pub command_line: String,
    /// Write the real-time viewer cache (`viewer_cache/`, see vcache.rs). Implies LOD meshes.
    pub viewer_cache: bool,
    /// Only the viewer cache (and textures): no USD layers.
    pub cache_only: bool,
    /// Hybrid LODs: detail states become Gaussian splats in the coarse levels (see splat.rs).
    pub lod_splats: bool,
    /// Resource-pack PBR maps (LabPBR) -> normal / ORM textures and emission.
    pub pbr: bool,
    pub pbr_emission: f32,
    /// Skip re-meshing and rewriting unchanged chunks/tiles using `duerer_incremental.json`.
    pub incremental: bool,
    /// Write MaterialX layers (`materials_mtlx.usda` + `world_mtlx.usda`).
    pub materialx: bool,
    /// Author `UsdLuxSphereLight` prims for small light-emitting blocks in `lights.usda`.
    pub usd_lights: bool,
    /// Quiet human stdout output (caller prints machine-readable JSON).
    pub quiet: bool,
}

/// Non-empty meshes of a chunk with their materials, sorted by material name.
fn sorted_meshes<'a>(ms: &'a BTreeMap<u32, crate::mesh::MeshBuf>, mats: &'a [crate::textures::Material]) -> Vec<(&'a crate::textures::Material, &'a crate::mesh::MeshBuf)> {
    let mut v: Vec<_> = ms.iter().filter(|(_, m)| m.quads > 0).map(|(id, m)| (&mats[*id as usize], m)).collect();
    v.sort_by(|a, b| a.0.name.cmp(&b.0.name));
    v
}

#[cfg(unix)]
pub fn peak_rss_bytes() -> u64 {
    unsafe {
        let mut u: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut u);
        if cfg!(target_os = "macos") { u.ru_maxrss as u64 } else { u.ru_maxrss as u64 * 1024 }
    }
}

#[cfg(windows)]
pub fn peak_rss_bytes() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    unsafe {
        let mut pmc: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        pmc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        if GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb) != 0 { pmc.PeakWorkingSetSize as u64 } else { 0 }
    }
}

#[cfg(not(any(unix, windows)))]
pub fn peak_rss_bytes() -> u64 {
    0
}

#[derive(Default, Debug)]
struct Timers {
    load: f64,
    bake: f64,
    tile: f64,
    flood: f64,
    mesh_write: f64,
    tint: f64,
}

pub fn run(o: &Options) -> Result<serde_json::Value> {
    let t0 = Instant::now();
    let reg = Registry::new();
    let is_litematic = crate::litematic::is_litematic_path(&o.world);
    let (info, source_kind, rdir, region_set, synth_chunks): (world::WorldInfo, &'static str, Option<PathBuf>, BTreeSet<(i32, i32)>, HashMap<(i32, i32), ChunkColumn>) =
        if is_litematic {
            let lit = crate::litematic::Litematic::load(&o.world)?;
            let info = world::WorldInfo {
                version_name: None,
                data_version: (lit.metadata.minecraft_data_version > 0).then_some(lit.metadata.minecraft_data_version),
                level_name: Some(lit.metadata.name.clone()),
            };
            let mut map = HashMap::new();
            for c in lit.to_chunks(&reg) {
                map.insert((c.cx, c.cz), c);
            }
            let mut rset = BTreeSet::new();
            for &(cx, cz) in map.keys() {
                rset.insert((cx.div_euclid(32), cz.div_euclid(32)));
            }
            if !o.quiet {
                println!(
                    "schematic: {} (DataVersion {}) | {} synthetic chunks",
                    info.level_name.as_deref().unwrap_or("?"),
                    info.data_version.map(|d| d.to_string()).unwrap_or("?".into()),
                    map.len()
                );
            }
            (info, "litematic", None, rset, map)
        } else {
            let info = world::read_world_info(&o.world)?;
            let rdir = world::region_dir(&o.world, &o.dimension)?;
            if !o.quiet {
                println!(
                    "world: {} | version {} (DataVersion {}) | dimension {} | regions in {}",
                    info.level_name.as_deref().unwrap_or("?"),
                    info.version_name.as_deref().unwrap_or("?"),
                    info.data_version.map(|d| d.to_string()).unwrap_or("?".into()),
                    o.dimension,
                    rdir.display()
                );
            }
            let regions = world::list_regions(&rdir)?;
            let rset: BTreeSet<(i32, i32)> = regions.iter().map(|(x, z, _)| (*x, *z)).collect();
            (info, "world", Some(rdir), rset, HashMap::new())
        };

    // ---- assets ----
    let mut assets = Assets::empty();
    let mut texture_note = String::new();
    if !o.no_textures {
        for p in &o.resourcepacks {
            assets.push(p).with_context(|| format!("resource pack {}", p.display()))?;
        }
        let jar = o.client_jar.clone().or_else(|| info.version_name.as_deref().and_then(world::find_client_jar)).or_else(|| world::find_client_jar(""));
        match jar {
            Some(j) => assets.push(&j)?,
            None => {
                if !assets.is_empty() {
                    texture_note = "WARNING: client jar not found; models/textures missing from the resource pack fall back to magenta".into();
                }
            }
        }
    }
    if assets.is_empty() {
        texture_note = "WARNING: NO ASSETS AVAILABLE (no client jar / resource pack). Falling back to FLAT COLOURS: every block is a plain cube with one colour per block type, no textures, no block models.".into();
    }
    if !texture_note.is_empty() && !o.quiet {
        println!("{texture_note}");
    }
    if !o.quiet {
        println!("asset sources: {:?}", assets.describe());
    }

    // ---- work list ----
    let mut by_region: BTreeMap<(i32, i32), Vec<(i32, i32)>> = BTreeMap::new();
    if is_litematic {
        for &(cx, cz) in synth_chunks.keys() {
            if let Some(c) = o.region {
                let (bx0, bx1, bz0, bz1) = (cx * 16, cx * 16 + 15, cz * 16, cz * 16 + 15);
                if bx1 < c.x1 || bx0 > c.x2 || bz1 < c.z1 || bz0 > c.z2 {
                    continue;
                }
            }
            by_region.entry((cx.div_euclid(32), cz.div_euclid(32))).or_default().push((cx, cz));
        }
        for v in by_region.values_mut() {
            v.sort();
        }
    } else {
        match o.region {
            Some(c) => {
                for cz in c.z1.div_euclid(16)..=c.z2.div_euclid(16) {
                    for cx in c.x1.div_euclid(16)..=c.x2.div_euclid(16) {
                        let r = (cx.div_euclid(32), cz.div_euclid(32));
                        if region_set.contains(&r) {
                            by_region.entry(r).or_default().push((cx, cz));
                        }
                    }
                }
            }
            None => {
                for &(rx, rz) in &region_set {
                    let v = by_region.entry((rx, rz)).or_default();
                    for lz in 0..32 {
                        for lx in 0..32 {
                            v.push((rx * 32 + lx, rz * 32 + lz));
                        }
                    }
                }
            }
        }
    }
    if by_region.is_empty() {
        bail!("nothing to export: no region files cover the requested area");
    }

    std::fs::create_dir_all(o.out.join("chunks"))?;
    std::fs::create_dir_all(o.out.join("regions"))?;
    std::fs::create_dir_all(o.out.join("textures"))?;
    if o.lod {
        std::fs::create_dir_all(o.out.join("overview"))?;
    }

    let fingerprint = crate::incremental::options_fingerprint(&crate::incremental::FingerprintInput {
        world: &o.world,
        resourcepacks: &o.resourcepacks,
        client_jar: o.client_jar.as_deref(),
        no_textures: o.no_textures,
        region: o.region,
        dimension: &o.dimension,
        cave_cull: o.cave_cull,
        seed_walls: o.seed_walls,
        closed_edges: o.closed_edges,
        water_opacity: o.water_opacity,
        format_ext: o.format.ext(),
        greedy: o.greedy,
        biome_tint: o.biome_tint,
        biome_blend: o.biome_blend,
        tint_step: o.tint_step,
        light_strength: o.light_strength,
        emission: o.emission,
        lod: o.lod,
        lod_center: o.lod_center,
        lod_distances: o.lod_distances,
        texture_scale: o.texture_scale,
        viewer_cache: o.viewer_cache,
        cache_only: o.cache_only,
        lod_splats: o.lod_splats,
        pbr: o.pbr,
        pbr_emission: o.pbr_emission,
        materialx: o.materialx,
        usd_lights: o.usd_lights,
    });
    let prev_manifest = if o.incremental { crate::incremental::Manifest::load(&o.out) } else { None };
    let mut next_manifest = crate::incremental::Manifest::new(fingerprint.clone());
    let (mut reused_chunks, mut rebuilt_chunks) = (0usize, 0usize);

    let mut mats = Materials::new(o.out.clone(), o.texture_scale);
    mats.light_strength = o.light_strength;
    mats.pbr = o.pbr;
    mats.pbr_emission = o.pbr_emission;
    let mut baker = Baker::new(&assets, mats);
    baker.emission = o.emission;
    let mut baked: Vec<Baked> = Vec::new();
    let color_maps = crate::biome::ColorMaps::load(&assets);
    let mut biome_colors: Vec<[[u8; 3]; 4]> = Vec::new();
    let mut tint_map: HashMap<(u32, [u8; 3]), u32> = HashMap::new();
    let tinting = o.biome_tint && !assets.is_empty();
    let font = (!assets.is_empty()).then(|| crate::font::Font::load(&assets, "minecraft:default"));
    let mut extra_map: HashMap<(Vec<crate::textures::Layer>, Option<crate::textures::MatKind>), u32> = HashMap::new();
    let (mut sign_glyphs, mut missing_glyphs, mut extra_count) = (0usize, 0usize, 0usize);
    let mut tm = Timers::default();
    let mut region_layers = Vec::new();
    let mut overview_layers = Vec::new();
    let (mut region_keys, mut overview_keys) = (Vec::new(), Vec::new());
    let mut overview_quads = 0usize;
    let mut splat_counts = [0usize; 3];
    let mut lod_quads = [0usize; 3];
    let mut lod_selection: Vec<(i32, i32, usize)> = Vec::new();
    let lod_center = o.lod_center.unwrap_or_else(|| o.region.map(|c| ((c.x1 + c.x2) / 2, (c.z1 + c.z2) / 2)).unwrap_or((0, 0)));
    let (mut n_loaded, mut n_exported, mut n_empty, mut n_partial) = (0usize, 0usize, 0usize, 0usize);
    let n_errors = AtomicUsize::new(0);
    let usd_out = !o.cache_only;
    let mut vw = if o.viewer_cache { Some(crate::vcache::Writer::new(&o.out)?) } else { None };
    let want_cells = vw.is_some();
    let (mut total_quads, mut total_bytes) = (0usize, 0u64);
    let mut block_entities = 0usize;
    let mut chunks_requested = 0usize;
    let (mut ymin, mut ymax) = (i32::MAX, i32::MIN);
    let mut usd_lights: Vec<crate::light::UsdPointLight> = Vec::new();

    for ((rx, rz), chunks) in &by_region {
        chunks_requested += chunks.len();
        let cx0 = chunks.iter().map(|c| c.0).min().unwrap() - 1;
        let cx1 = chunks.iter().map(|c| c.0).max().unwrap() + 1;
        let cz0 = chunks.iter().map(|c| c.1).min().unwrap() - 1;
        let cz1 = chunks.iter().map(|c| c.1).max().unwrap() + 1;

        // ---- load (tile incl. halo) ----
        let t = Instant::now();
        let coords: Vec<(i32, i32)> = (cz0..=cz1).flat_map(|z| (cx0..=cx1).map(move |x| (x, z))).collect();
        let owned_loaded: Vec<ChunkColumn>;
        let loaded_refs: Vec<&ChunkColumn> = if is_litematic {
            coords.iter().filter_map(|c| synth_chunks.get(c)).collect()
        } else {
            let rdir_ref = rdir.as_ref().unwrap();
            let mut files: HashMap<(i32, i32), RegionFile> = HashMap::new();
            for frz in cz0.div_euclid(32)..=cz1.div_euclid(32) {
                for frx in cx0.div_euclid(32)..=cx1.div_euclid(32) {
                    if region_set.contains(&(frx, frz)) {
                        let p = rdir_ref.join(format!("r.{frx}.{frz}.mca"));
                        files.insert((frx, frz), RegionFile::open(&p)?);
                    }
                }
            }
            let raw: Vec<ChunkColumn> = coords
                .par_iter()
                .filter_map(|&(cx, cz)| {
                    let f = files.get(&(cx.div_euclid(32), cz.div_euclid(32)))?;
                    let (lx, lz) = (cx.rem_euclid(32) as usize, cz.rem_euclid(32) as usize);
                    if !f.has_chunk(lx, lz) {
                        return None;
                    }
                    match anvil::load_chunk(f, lx, lz, &reg) {
                        Ok(c) => c,
                        Err(e) => {
                            eprintln!("chunk {cx},{cz}: {e:#}");
                            n_errors.fetch_add(1, Ordering::Relaxed);
                            None
                        }
                    }
                })
                .collect();
            drop(files);
            let partial = raw.iter().filter(|c| !c.is_full()).count();
            n_partial += partial;
            owned_loaded = raw.into_iter().filter(|c| c.is_full()).collect();
            owned_loaded.iter().collect()
        };
        tm.load += t.elapsed().as_secs_f64();
        if loaded_refs.is_empty() {
            continue;
        }
        n_loaded += loaded_refs.len();

        // ---- bake any new block states ----
        let t = Instant::now();
        let states = reg.snapshot();
        for s in &states[baked.len()..] {
            baked.push(baker.bake(s).with_context(|| format!("baking {}", s.key()))?);
        }
        tm.bake += t.elapsed().as_secs_f64();

        // ---- dense tile ----
        let t = Instant::now();
        let smin = loaded_refs.iter().filter_map(|c| c.sections.first().map(|s| s.0)).min().unwrap_or(0);
        let smax = loaded_refs.iter().filter_map(|c| c.sections.last().map(|s| s.0)).max().unwrap_or(0);
        // One extra empty section on top so the sky is always above the highest block.
        let (min_y, height) = (smin * 16, ((smax - smin + 2) * 16) as usize);
        let mut tile = Tile::new(cx0, cz0, (cx1 - cx0 + 1) as usize, (cz1 - cz0 + 1) as usize, min_y, height);
        for &c in &loaded_refs {
            tile.insert(c);
        }
        tm.tile += t.elapsed().as_secs_f64();
        let t = Instant::now();
        if o.cave_cull {
            let opaque: Vec<bool> = baked.iter().map(|b| b.opaque).collect();
            let closed = o.closed_edges && o.region.is_some();
            // With closed edges the export boundary is a visible cross-section: seed there.
            // Otherwise keep the conservative tile-wall seeding.
            tile.flood(&opaque, o.seed_walls && !closed, if closed { o.region } else { None });
        } else {
            tile.mark_all_visible();
        }
        tm.flood += t.elapsed().as_secs_f64();

        // ---- mesh + write ----
        let wanted: BTreeSet<(i32, i32)> = chunks.iter().copied().collect();
        let to_mesh: Vec<&ChunkColumn> = loaded_refs.iter().copied().filter(|c| wanted.contains(&(c.cx, c.cz))).collect();
        block_entities += to_mesh.iter().map(|c| c.block_entities).sum::<usize>();

        // Optional UsdLuxSphereLight collection
        if o.usd_lights && usd_out {
            let states_snap = reg.snapshot();
            for &c in &to_mesh {
                let (lcx, lcz) = ((c.cx - tile.cx0) as usize, (c.cz - tile.cz0) as usize);
                for (sy, _) in &c.sections {
                    let base_y = sy * 16 - tile.min_y;
                    if base_y < 0 || base_y as usize + 16 > tile.height {
                        continue;
                    }
                    for ly in 0..16usize {
                        let wy = sy * 16 + ly as i32;
                        for lz in 0..16usize {
                            let wz = c.cz * 16 + lz as i32;
                            if let Some(cl) = o.region
                                && (wz < cl.z1 || wz > cl.z2)
                            {
                                continue;
                            }
                            for lx in 0..16usize {
                                let wx = c.cx * 16 + lx as i32;
                                if let Some(cl) = o.region
                                    && (wx < cl.x1 || wx > cl.x2)
                                {
                                    continue;
                                }
                                let id = tile.blocks[tile.idx(lcx * 16 + lx, base_y as usize + ly, lcz * 16 + lz)];
                                if id != crate::registry::AIR
                                    && let Some(pl) = crate::light::usd_point_light(&states_snap[id as usize], wx, wy, wz)
                                {
                                    usd_lights.push(pl);
                                }
                            }
                        }
                    }
                }
            }
        }

        // ---- biome tints: colours for new biomes, then materials for every needed colour ----
        let t = Instant::now();
        if tinting {
            for name in &reg.biome_names()[biome_colors.len()..] {
                biome_colors.push(crate::biome::biome_colors(&assets, &color_maps, name));
            }
            let needed = to_mesh.par_iter().map(|c| collect_tints(&tile, &baked, c.cx, c.cz, o.region, &biome_colors, o.biome_blend, o.tint_step)).reduce(
                std::collections::HashSet::new,
                |mut a, b| {
                    a.extend(b);
                    a
                },
            );
            let mut needed: Vec<_> = needed.into_iter().filter(|k| !tint_map.contains_key(k)).collect();
            needed.sort();
            for (tpl, col) in needed {
                let (spec, force) = baker.templates[tpl as usize].clone();
                let layers: Vec<crate::textures::Layer> = spec.into_iter().map(|(tex, b)| crate::textures::Layer { tex, tint: b.then_some(col) }).collect();
                let id = baker.mats.get(&assets, &layers, force)?;
                tint_map.insert((tpl, col), id);
            }
        }
        tm.tint += t.elapsed().as_secs_f64();
        // ---- block-entity extras (sign text, banner patterns): geometry + materials ----
        let placed: Vec<Vec<crate::mesh::Placed>> = if assets.is_empty() {
            vec![Vec::new(); to_mesh.len()]
        } else {
            let states = reg.snapshot();
            let per_chunk: Vec<(Vec<([i32; 3], Vec<crate::bentity::Extra>)>, usize, usize)> = to_mesh
                .par_iter()
                .map(|c| {
                    let mut st = crate::bentity::Stats { glyphs: 0, missing: 0 };
                    let mut v = Vec::new();
                    for t in &c.block_entity_tags {
                        let (Some(x), Some(y), Some(z)) = (t.get("x").and_then(|v| v.as_i32()), t.get("y").and_then(|v| v.as_i32()), t.get("z").and_then(|v| v.as_i32())) else {
                            continue;
                        };
                        if let crate::mesh::Cell::Block(id, _) = tile.cell(x, y, z) {
                            let ex = crate::bentity::extras(&states[id as usize], t, font.as_ref(), &mut st);
                            if !ex.is_empty() {
                                v.push(([x, y, z], ex));
                            }
                        }
                    }
                    (v, st.glyphs, st.missing)
                })
                .collect();
            let mut placed = Vec::with_capacity(per_chunk.len());
            for (v, g, m) in per_chunk {
                sign_glyphs += g;
                missing_glyphs += m;
                let mut p = Vec::new();
                for (pos, exs) in v {
                    for e in exs {
                        extra_count += 1;
                        let key = (e.layers, e.kind);
                        let id = match extra_map.get(&key) {
                            Some(&id) => id,
                            None => {
                                let id = baker.mats.get(&assets, &key.0, key.1)?;
                                extra_map.insert(key, id);
                                id
                            }
                        };
                        p.push((pos, id, e.quads));
                    }
                }
                placed.push(p);
            }
            placed
        };
        let tint_ctx = TintCtx { colors: &biome_colors, map: &tint_map, radius: o.biome_blend, step: o.tint_step };
        let tints = tinting.then_some(&tint_ctx);
        let t = Instant::now();
        let mats_list = &baker.mats.list;
        let out_dir = &o.out;
        let clip = o.region;
        let cave = o.cave_cull;
        let closed = o.closed_edges;
        let fmt = o.format;
        let greedy = o.greedy;
        let lm: Vec<Option<crate::lod::LodMats>> = if o.lod { baked.iter().map(crate::lod::lod_mats).collect() } else { Vec::new() };
        let lod_keys: Vec<String> = if lm.is_empty() { Vec::new() } else { reg.snapshot().iter().take(baked.len()).map(|s| s.key()).collect() };
        let detail: Option<Vec<bool>> = o.lod_splats.then(|| baked.iter().map(|b| crate::splat::is_detail(b, &baker.mats)).collect());
        let lod_ctx = (!lm.is_empty()).then(|| crate::lod::LodCtx::new_excluding(&tile, &baked, &baker.mats, &lm, &lod_keys, detail.as_deref()));
        let sun = crate::splat::sun_dir();
        let can_skip_usd = o.incremental && !o.viewer_cache;
        // Precompute reusable LOD tiles when --incremental --lod is active.
        let mut lod_tile_groups: BTreeMap<(i32, i32), Vec<usize>> = BTreeMap::new();
        let mut reused_tiles: BTreeMap<(i32, i32), crate::incremental::TileRecord> = BTreeMap::new();
        if o.lod {
            for (idx, &c) in to_mesh.iter().enumerate() {
                lod_tile_groups.entry((c.cz.div_euclid(usd::TILE), c.cx.div_euclid(usd::TILE))).or_default().push(idx);
            }
            if can_skip_usd {
                for (&(tz, tx), idxs) in &lod_tile_groups {
                    let tile_cols: Vec<&ChunkColumn> = idxs.iter().map(|&i| to_mesh[i]).collect();
                    let tile_path = out_dir.join(usd::tile_file(tx, tz));
                    if let Some(trec) = crate::incremental::can_reuse_tile(prev_manifest.as_ref(), &fingerprint, tx, tz, &tile_cols, &tile_path) {
                        reused_tiles.insert((tz, tx), trec);
                    }
                }
            }
        }
        let chunk_skip: Vec<Option<crate::incremental::ChunkRecord>> = if can_skip_usd && !o.lod {
            to_mesh
                .iter()
                .map(|c| {
                    let path = out_dir.join("chunks").join(format!("c.{}.{}.{}", c.cx, c.cz, fmt.ext()));
                    crate::incremental::can_reuse_chunk(prev_manifest.as_ref(), &fingerprint, c, &path)
                })
                .collect()
        } else if o.lod && !reused_tiles.is_empty() {
            to_mesh
                .iter()
                .map(|c| {
                    let tkey = (c.cz.div_euclid(usd::TILE), c.cx.div_euclid(usd::TILE));
                    if reused_tiles.contains_key(&tkey) { prev_manifest.as_ref().and_then(|m| m.chunks.get(&(c.cx, c.cz)).cloned()) } else { None }
                })
                .collect()
        } else {
            vec![None; to_mesh.len()]
        };

        // full meshes, coarse levels, splats per coarse level (empty without --lod-splats)
        type Lods = (BTreeMap<u32, crate::mesh::MeshBuf>, Vec<BTreeMap<u32, crate::mesh::MeshBuf>>, Vec<crate::splat::Splats>);
        type Cells = Option<(i32, Vec<crate::vcache::VCell>)>;
        type Done = (i32, i32, usize, u64, f32, f32, [usize; 3], usize, Option<Lods>, Cells);
        enum MeshRes {
            Reused(i32, i32, crate::incremental::ChunkRecord),
            Rebuilt(Option<Done>, i32, i32, i64, i64, u64),
        }
        let results: Vec<Result<MeshRes>> = to_mesh
            .par_iter()
            .zip(placed.par_iter())
            .zip(chunk_skip.par_iter())
            .map(|((c, extras), skip)| {
                if let Some(rec) = skip {
                    return Ok(MeshRes::Reused(c.cx, c.cz, rec.clone()));
                }
                let (meshes, dquads, squads) = crate::mesh::mesh_chunk_detail(&tile, &baked, c.cx, c.cz, clip, cave, closed, greedy, tints, extras, detail.as_deref());
                let sort = |ms| sorted_meshes(ms, mats_list);
                let sorted = sort(&meshes);
                if sorted.is_empty() {
                    return Ok(MeshRes::Rebuilt(None, c.cx, c.cz, c.last_update, c.inhabited_time, c.data_hash));
                }
                let mut cells = None;
                // per coarse level: origins of the cells whose solid blocks the coarse mesh drops
                let mut dropped: Vec<Vec<[i32; 3]>> = Vec::new();
                let lods: Vec<BTreeMap<u32, crate::mesh::MeshBuf>> = if lm.is_empty() {
                    Vec::new()
                } else {
                    crate::lod::FACTORS
                        .iter()
                        .map(|&f| {
                            let (m, c8, dr) =
                                crate::lod::mesh_chunk_lod_dropped(&tile, &baked, lod_ctx.as_ref().unwrap(), c.cx, c.cz, f, clip, cave, closed, tints, want_cells && f == 8);
                            if c8.is_some() {
                                cells = c8;
                            }
                            dropped.push(dr);
                            m
                        })
                        .collect()
                };
                let mut lq = [0usize; 3];
                for (i, l) in lods.iter().enumerate() {
                    lq[i] = l.values().map(|m| m.quads).sum();
                }
                // distance-based default selection (chunk centre to the LOD centre)
                let (dx, dz) = ((c.cx * 16 + 8 - lod_center.0) as f32, (c.cz * 16 + 8 - lod_center.1) as f32);
                let dist = (dx * dx + dz * dz).sqrt();
                let sel = if lods.is_empty() { 0 } else { o.lod_distances.iter().position(|&d| dist < d).unwrap_or(3) };
                let quads = sorted.iter().map(|(_, m)| m.quads).sum();
                let (mut lo, mut hi) = (f32::MAX, f32::MIN);
                for (_, m) in &sorted {
                    let (a, b) = m.extent();
                    lo = lo.min(a[1]);
                    hi = hi.max(b[1]);
                }
                if o.lod {
                    // LOD exports write one layer per tile after all chunks are meshed
                    drop(sorted);
                    // splats per coarse level: detail quads + the quads of solid blocks in dropped cells
                    // (thin trunks, poles, single blocks the re-voxeliser loses)
                    let splats: Vec<crate::splat::Splats> = if detail.is_some() {
                        crate::lod::FACTORS
                            .iter()
                            .zip(&dropped)
                            .map(|(&f, dr)| {
                                let set: std::collections::HashSet<[i32; 3]> = dr.iter().copied().collect();
                                let mut q = dquads.clone();
                                q.extend(squads.iter().filter(|(b, _)| set.contains(&b.map(|v| v.div_euclid(f) * f))).map(|(_, d)| *d));
                                crate::splat::build(&q, mats_list, f as f32, sun)
                            })
                            .collect()
                    } else {
                        Vec::new()
                    };
                    return Ok(MeshRes::Rebuilt(
                        Some((c.cx, c.cz, quads, 0, lo, hi, lq, sel, Some((meshes, lods, splats)), cells)),
                        c.cx,
                        c.cz,
                        c.last_update,
                        c.inhabited_time,
                        c.data_hash,
                    ));
                }
                let path = out_dir.join("chunks").join(format!("c.{}.{}.{}", c.cx, c.cz, fmt.ext()));
                let variants: Vec<usd::Variant> = vec![(crate::lod::NAMES[0], sorted)];
                let bytes = usd::write_chunk_layer(&path, c.cx, c.cz, &variants, o.lod_distances, fmt)?;
                Ok(MeshRes::Rebuilt(Some((c.cx, c.cz, quads, bytes, lo, hi, lq, sel, None, cells)), c.cx, c.cz, c.last_update, c.inhabited_time, c.data_hash))
            })
            .collect();
        let mut refs = Vec::new();
        // LOD: chunk results per tile (tz, tx)
        let mut outs: Vec<(i32, i32, i32, i32, usize, Lods)> = Vec::new();
        for r in results {
            match r? {
                MeshRes::Reused(cx, cz, rec) => {
                    reused_chunks += 1;
                    if rec.empty {
                        n_empty += 1;
                    } else {
                        n_exported += 1;
                        if rec.lod_sel > 0 {
                            lod_selection.push((cx, cz, rec.lod_sel));
                        }
                        total_quads += rec.quads;
                        ymin = ymin.min(rec.y_min);
                        ymax = ymax.max(rec.y_max);
                        refs.push((cz, cx));
                    }
                    next_manifest.chunks.insert((cx, cz), rec);
                }
                MeshRes::Rebuilt(None, cx, cz, last_update, inhabited_time, data_hash) => {
                    rebuilt_chunks += 1;
                    n_empty += 1;
                    next_manifest
                        .chunks
                        .insert((cx, cz), crate::incremental::ChunkRecord { last_update, inhabited_time, data_hash, empty: true, quads: 0, y_min: 0, y_max: 0, lod_sel: 0 });
                }
                MeshRes::Rebuilt(Some((cx, cz, q, b, lo, hi, lq, sel, lods, cells)), _, _, last_update, inhabited_time, data_hash) => {
                    rebuilt_chunks += 1;
                    if let (Some(w), Some((my, cs))) = (vw.as_mut(), cells) {
                        w.add_chunk_cells(cx, cz, my, &cs);
                    }
                    if let (Some(w), Some(l)) = (vw.as_mut(), lods.as_ref())
                        && let Some(s3) = l.2.get(2)
                    {
                        w.add_chunk_splats(cx, cz, s3);
                    }
                    if let Some(l) = lods {
                        for (i, sp) in l.2.iter().enumerate() {
                            splat_counts[i] += sp.len();
                        }
                        outs.push((cx, cz, lo.floor() as i32, hi.ceil() as i32, sel, l));
                    }
                    n_exported += 1;
                    for i in 0..3 {
                        lod_quads[i] += lq[i];
                    }
                    if sel > 0 {
                        lod_selection.push((cx, cz, sel));
                    }
                    total_quads += q;
                    total_bytes += b;
                    let (y0, y1) = (lo.floor() as i32, hi.ceil() as i32);
                    ymin = ymin.min(y0);
                    ymax = ymax.max(y1);
                    refs.push((cz, cx));
                    next_manifest
                        .chunks
                        .insert((cx, cz), crate::incremental::ChunkRecord { last_update, inhabited_time, data_hash, empty: false, quads: q, y_min: y0, y_max: y1, lod_sel: sel });
                }
            }
        }
        refs.sort();
        let mut n_tiles = 0usize;
        if !refs.is_empty() {
            let name = format!("r.{rx}.{rz}.usda");
            if o.lod {
                outs.sort_by_key(|c| (c.1, c.0));
                let mut groups: BTreeMap<(i32, i32), Vec<usize>> = BTreeMap::new();
                for (i, c) in outs.iter().enumerate() {
                    groups.entry((c.1.div_euclid(usd::TILE), c.0.div_euclid(usd::TILE))).or_default().push(i);
                }
                let groups: Vec<((i32, i32), Vec<usize>)> = groups.into_iter().collect();
                n_tiles = groups.len() + reused_tiles.len();
                // viewer cache: one blob per tile and level (0..3)
                if let Some(w) = vw.as_mut() {
                    let blobs: Vec<crate::vcache::Blob> = groups
                        .par_iter()
                        .flat_map_iter(|((tz, tx), idx)| {
                            (0..4u32)
                                .filter_map(|lv| {
                                    let parts: Vec<(&BTreeMap<u32, crate::mesh::MeshBuf>, [f32; 3])> = idx
                                        .iter()
                                        .map(|&i| {
                                            let c = &outs[i];
                                            let m = if lv == 0 { &c.5.0 } else { &c.5.1[lv as usize - 1] };
                                            (m, [((c.0 - tx * usd::TILE) * 16) as f32, 0.0, ((c.1 - tz * usd::TILE) * 16) as f32])
                                        })
                                        .collect();
                                    // detail splats of levels 1..3 (none at level 0 or without --lod-splats)
                                    let sparts: Vec<(&crate::splat::Splats, [f32; 3])> = if lv == 0 {
                                        Vec::new()
                                    } else {
                                        idx.iter()
                                            .filter_map(|&i| {
                                                let c = &outs[i];
                                                c.5.2.get(lv as usize - 1).map(|s| (s, [((c.0 - tx * usd::TILE) * 16) as f32, 0.0, ((c.1 - tz * usd::TILE) * 16) as f32]))
                                            })
                                            .collect()
                                    };
                                    crate::vcache::encode(lv, *tx, *tz, &parts, &sparts, mats_list)
                                })
                                .collect::<Vec<_>>()
                        })
                        .collect();
                    w.write_region(*rx, *rz, blobs)?;
                }
                // tile layers, in parallel (only rebuilt tiles; reused tiles stay untouched on disk)
                let written: Vec<Result<u64>> = groups
                    .par_iter()
                    .filter(|_| usd_out)
                    .map(|((tz, tx), idx)| {
                        let chunks: Vec<(i32, i32, Vec<usd::Variant>, &[crate::splat::Splats])> = idx
                            .iter()
                            .map(|&i| {
                                let c = &outs[i];
                                let mut v: Vec<usd::Variant> = vec![(crate::lod::NAMES[0], sorted_meshes(&c.5.0, mats_list))];
                                for (k, l) in c.5.1.iter().enumerate() {
                                    v.push((crate::lod::NAMES[k + 1], sorted_meshes(l, mats_list)));
                                }
                                (c.0, c.1, v, &c.5.2[..])
                            })
                            .collect();
                        usd::write_tile_layer(&out_dir.join(usd::tile_file(*tx, *tz)), &chunks, o.lod_distances)
                    })
                    .collect();
                for w in written {
                    total_bytes += w?;
                }
                // region layer (tile payloads + static LOD choice) and overview (coarsest level per tile)
                let mut entries = Vec::new();
                let mut ov_tiles: Vec<(i32, i32, i32, i32, BTreeMap<u32, crate::mesh::MeshBuf>)> = Vec::new();
                for ((tz, tx), trec) in &reused_tiles {
                    entries.push(usd::TileEntry { tx: *tx, tz: *tz, y0: trec.y0, y1: trec.y1, chunks: trec.chunks.clone() });
                    next_manifest.tiles.insert((*tx, *tz), trec.clone());
                }
                for ((tz, tx), idx) in &groups {
                    let (y0, y1) = idx.iter().fold((i32::MAX, i32::MIN), |a, &i| (a.0.min(outs[i].2), a.1.max(outs[i].3)));
                    let tchunks: Vec<(i32, i32, usize)> = idx.iter().map(|&i| (outs[i].0, outs[i].1, outs[i].4)).collect();
                    next_manifest.tiles.insert((*tx, *tz), crate::incremental::TileRecord { y0, y1, chunks: tchunks.clone() });
                    entries.push(usd::TileEntry { tx: *tx, tz: *tz, y0, y1, chunks: tchunks });
                    let mut merged: BTreeMap<u32, crate::mesh::MeshBuf> = BTreeMap::new();
                    for &i in idx {
                        let c = &outs[i];
                        if let Some(coarsest) = c.5.1.last() {
                            let off = [((c.0 - tx * usd::TILE) * 16) as f32, 0.0, ((c.1 - tz * usd::TILE) * 16) as f32];
                            for (mid, m) in coarsest {
                                merged.entry(*mid).or_default().append(m, off);
                            }
                        }
                    }
                    if !merged.is_empty() {
                        ov_tiles.push((*tx, *tz, y0, y1, merged));
                    }
                }
                entries.sort_by_key(|e| (e.tz, e.tx));
                drop(outs);
                if usd_out {
                    total_bytes += usd::write_payload_region(&o.out.join("regions").join(&name), &entries)?;
                }
                let oname = format!("r.{rx}.{rz}.usdc");
                let opath = o.out.join("overview").join(&oname);
                let all_tiles_reused = groups.is_empty() && !reused_tiles.is_empty() && opath.is_file();
                if all_tiles_reused && usd_out {
                    overview_layers.push(format!("./overview/{oname}"));
                    overview_keys.push((*rx, *rz));
                } else {
                    // If a region has both reused and dirty tiles, build coarsest lod3 for reused tiles in the overview.
                    if !reused_tiles.is_empty() && usd_out {
                        for ((tz, tx), trec) in &reused_tiles {
                            let mut merged: BTreeMap<u32, crate::mesh::MeshBuf> = BTreeMap::new();
                            for &(cx, cz, _) in &trec.chunks {
                                let (m, _, _) =
                                    crate::lod::mesh_chunk_lod_dropped(&tile, &baked, lod_ctx.as_ref().unwrap(), cx, cz, crate::lod::FACTORS[2], clip, cave, closed, tints, false);
                                let off = [((cx - tx * usd::TILE) * 16) as f32, 0.0, ((cz - tz * usd::TILE) * 16) as f32];
                                for (mid, mb) in &m {
                                    merged.entry(*mid).or_default().append(mb, off);
                                }
                            }
                            if !merged.is_empty() {
                                ov_tiles.push((*tx, *tz, trec.y0, trec.y1, merged));
                            }
                        }
                    }
                    ov_tiles.sort_by_key(|t| (t.1, t.0));
                    let ov: Vec<usd::OverviewTile> = ov_tiles.iter().map(|t| (t.0, t.1, t.2, t.3, sorted_meshes(&t.4, &baker.mats.list))).collect();
                    overview_quads += ov.iter().flat_map(|t| t.4.iter()).map(|(_, m)| m.quads).sum::<usize>();
                    if !ov.is_empty() && usd_out {
                        total_bytes += usd::write_overview_layer(&opath, &ov)?;
                        overview_layers.push(format!("./overview/{oname}"));
                        overview_keys.push((*rx, *rz));
                    }
                }
            } else {
                let refs: Vec<String> = refs.iter().map(|(cz, cx)| format!("../chunks/c.{cx}.{cz}.{}", o.format.ext())).collect();
                total_bytes += usd::write_ref_layer(&o.out.join("regions").join(&name), &refs, "")?;
            }
            region_layers.push(format!("./regions/{name}"));
            region_keys.push((*rx, *rz));
        }
        tm.mesh_write += t.elapsed().as_secs_f64();
        if !o.quiet {
            println!(
                "region {rx},{rz}: tile {}x{} chunks, {} loaded, {} chunks written{}, {:.2}s total so far, peak RSS {} MB",
                cx1 - cx0 + 1,
                cz1 - cz0 + 1,
                loaded_refs.len(),
                refs.len(),
                if o.lod { format!(" in {n_tiles} tile layers") } else { String::new() },
                t0.elapsed().as_secs_f64(),
                peak_rss_bytes() / (1 << 20)
            );
        }
    }

    if o.incremental {
        next_manifest.save(&o.out)?;
    }

    let mats = &baker.mats;
    let vstats = match vw.take() {
        Some(w) => {
            let t = Instant::now();
            let vinfo = format!("duerer {} | {} | {} | {}", env!("CARGO_PKG_VERSION"), info.version_name.as_deref().unwrap_or("?"), o.dimension, o.command_line);
            let mut v = w.finish(&mats.list, &o.out, &vinfo, &crate::vcache::PipelineMeta { mc_version: info.version_name.as_deref().unwrap_or(""), source_kind, pbr: o.pbr })?;
            v["finish_seconds"] = serde_json::json!(t.elapsed().as_secs_f64());
            if !o.quiet {
                println!("viewer cache: {v}");
            }
            v
        }
        None => serde_json::Value::Null,
    };
    let merged_lights = if o.usd_lights && usd_out { crate::light::merge_and_cap_lights(usd_lights, 512) } else { Vec::new() };
    let usd_lights_count = merged_lights.len();
    if usd_out {
        total_bytes += usd::write_materials(&o.out.join("materials.usda"), &mats.list, o.water_opacity, o.lod)?;
        total_bytes += usd::write_cycles_materials(&o.out.join("materials_cycles.usda"), &mats.list, o.water_opacity)?;
        if o.materialx {
            total_bytes += usd::write_mtlx_materials(&o.out.join("materials_mtlx.usda"), &mats.list, o.water_opacity)?;
        }
        {
            // Sky gradient as a lat-long environment texture: Storm needs a texture on a DomeLight
            // (else it warns every frame), and both Storm and Cycles light from it.
            let (w, h) = (128u32, 64u32);
            let sky = image::RgbImage::from_fn(w, h, |_, y| {
                let v = y as f32 / (h - 1) as f32; // 0 = zenith, 0.5 = horizon, 1 = nadir
                let mix = |a: [f32; 3], b: [f32; 3], t: f32| [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t.clamp(0.0, 1.0));
                let c = if v < 0.5 { mix([0.35, 0.55, 0.92], [0.78, 0.86, 0.97], v / 0.5) } else { mix([0.62, 0.62, 0.60], [0.30, 0.29, 0.27], (v - 0.5) / 0.5) };
                image::Rgb(c.map(|x| (x * 255.0).round() as u8))
            });
            sky.save(o.out.join("textures").join("sky.png"))?;
            total_bytes += usd::write_lights_layer(&o.out.join("lights.usda"), &merged_lights)?;
            let mut w = String::from(
                "#usda 1.0\n(\n    defaultPrim = \"World\"\n    metersPerUnit = 1\n    upAxis = \"Y\"\n    doc = \"Open this instead of world.usda in renderers that use the Cycles Hydra delegate (native Cycles materials, sun + sky).\"\n    subLayers = [\n        @./lights.usda@,\n        @./materials_cycles.usda@,\n        @./world.usda@\n    ]\n)\n\n",
            );
            std::fs::write(o.out.join("world_cycles.usda"), &w)?;
            total_bytes += w.len() as u64;
            if o.materialx {
                w = String::from(
                    "#usda 1.0\n(\n    defaultPrim = \"World\"\n    metersPerUnit = 1\n    upAxis = \"Y\"\n    doc = \"Open this instead of world.usda in MaterialX / OpenPBR Hydra delegates (Storm, Karma, Blender MaterialX).\"\n    subLayers = [\n        @./lights.usda@,\n        @./materials_mtlx.usda@,\n        @./world.usda@\n    ]\n)\n\n",
                );
                std::fs::write(o.out.join("world_mtlx.usda"), &w)?;
                total_bytes += w.len() as u64;
            }
        }
        let mut root_refs = vec!["./materials.usda".to_string()];
        // LOD exports: the static LOD choice lives in the region layers (overs inside each tile prim;
        // a root sublayer listing every chunk would be ~400 MB of text for a whole world).
        root_refs.extend(region_layers.iter().cloned());
        let world_str = o.world.display().to_string();
        let custom = usd::format_custom_layer_data(&usd::StageMetadata {
            duerer_version: env!("CARGO_PKG_VERSION"),
            mc_version: info.version_name.as_deref().unwrap_or(""),
            data_version: info.data_version.unwrap_or(0),
            dimension: &o.dimension,
            source_kind,
            world: &world_str,
            command: &o.command_line,
        });
        if o.lod {
            total_bytes += usd::write_streaming_world(&o.out.join("world.usda"), &custom, "./materials.usda", &region_keys, &overview_keys)?;
        } else {
            total_bytes += usd::write_ref_layer(&o.out.join("world.usda"), &root_refs, &custom)?;
        }
    }
    let tex_bytes: u64 = std::fs::read_dir(o.out.join("textures"))?.flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum();

    let no_geom: BTreeSet<String> = reg.snapshot().iter().zip(&baked).filter(|(_, b)| b.no_geometry).map(|(s, _)| s.short_name().to_string()).collect();
    let elapsed = t0.elapsed().as_secs_f64();
    let threads = rayon::current_num_threads();
    let stats = serde_json::json!({
        "duerer_version": env!("CARGO_PKG_VERSION"),
        "source_kind": source_kind,
        "command": o.command_line,
        "threads": threads,
        "dimension": o.dimension,
        "region_blocks": o.region.map(|c| vec![c.x1, c.z1, c.x2, c.z2]),
        "chunks_requested": chunks_requested,
        "chunks_loaded_incl_halo": n_loaded,
        "chunks_skipped_not_full": n_partial,
        "chunk_errors": n_errors.load(Ordering::Relaxed),
        "chunks_exported": n_exported,
        "chunks_empty": n_empty,
        "incremental": o.incremental,
        "reused_chunks": reused_chunks,
        "rebuilt_chunks": rebuilt_chunks,
        "materialx": o.materialx,
        "usd_lights": usd_lights_count,
        "quads": total_quads,
        "block_states": baked.len(),
        "materials": mats.list.len(),
        "layer_bytes": total_bytes,
        "texture_bytes": tex_bytes,
        "y_range_emitted": [ymin, ymax],
        "block_entities_skipped": block_entities,
        "states_without_geometry": no_geom,
        "missing_textures": mats.missing_textures,
        "animated_textures_cropped_to_frame0": mats.animated_cropped.len(),
        "asset_sources": assets.describe(),
        "texture_note": texture_note,
        "cave_cull": o.cave_cull,
        "closed_edges": o.closed_edges,
        "water_opacity": o.water_opacity,
        "chunk_format": o.format.ext(),
        "greedy": o.greedy,
        "biome_tint": tinting,
        "biome_blend": o.biome_blend,
        "tint_step": o.tint_step,
        "biomes_seen": reg.biome_names().len().saturating_sub(1),
        "tint_materials": tint_map.len(),
        "lod": o.lod,
        "lod_center": [lod_center.0, lod_center.1],
        "lod_distances": o.lod_distances,
        "lod_quads": lod_quads,
        "lod_splats": o.lod_splats,
        "splats_per_level": splat_counts,
        "chunk_payloads": o.lod,
        "overview_layers": overview_layers.len(),
        "overview_quads": overview_quads,
        "lod_selected_counts": [n_exported - lod_selection.len(), lod_selection.iter().filter(|s| s.2 == 1).count(), lod_selection.iter().filter(|s| s.2 == 2).count(), lod_selection.iter().filter(|s| s.2 == 3).count()],
        "pbr": o.pbr,
        "pbr_materials_normal_specular": baker.mats.pbr_counts,
        "emissive_materials": baker.mats.list.iter().filter(|m| m.emissive.is_some()).count(),
        "light_strength": o.light_strength,
        "block_entity_extras": extra_count,
        "sign_glyphs": sign_glyphs,
        "missing_glyphs": missing_glyphs,
        "extra_materials": extra_map.len(),
        "seconds": {
            "total": elapsed,
            "load": tm.load, "bake": tm.bake, "tint": tm.tint, "tile": tm.tile, "flood": tm.flood, "mesh_write": tm.mesh_write
        },
        "chunks_per_second": if elapsed > 0.0 { n_exported as f64 / elapsed } else { 0.0 },
        "peak_rss_mb": peak_rss_bytes() as f64 / (1u64 << 20) as f64,
        "viewer_cache": vstats,
    });
    std::fs::write(o.out.join("export_stats.json"), serde_json::to_string_pretty(&stats)?)?;
    if !o.quiet {
        println!(
            "done: {} chunk layers, {} quads, {} materials, {:.1} MB layers + {:.1} MB textures in {:.2}s ({:.1} chunks/s, {} threads), peak RSS {:.0} MB",
            n_exported,
            total_quads,
            mats.list.len(),
            total_bytes as f64 / 1e6,
            tex_bytes as f64 / 1e6,
            elapsed,
            n_exported as f64 / elapsed.max(1e-9),
            threads,
            peak_rss_bytes() as f64 / (1u64 << 20) as f64
        );
        if o.incremental {
            println!("incremental: {reused_chunks} reused, {rebuilt_chunks} rebuilt");
        }
        if !no_geom.is_empty() {
            println!("skipped (no JSON geometry, mostly block entities – TODO): {}", no_geom.iter().cloned().collect::<Vec<_>>().join(", "));
        }
        if !mats.missing_textures.is_empty() {
            println!("missing textures ({}): {:?}", mats.missing_textures.len(), mats.missing_textures);
        }
    }
    Ok(stats)
}
