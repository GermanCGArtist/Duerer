//! Incremental / dirty-chunk export manifest (`duerer_incremental.json`).
//!
//! Tracks per-chunk `(LastUpdate, InhabitedTime, data_hash)` and an export-options
//! fingerprint (excluding `--incremental` and `--threads`) so unchanged chunk/tile USD
//! layers can be skipped on re-export while manifests are cleanly refreshed.

use crate::anvil::ChunkColumn;
use crate::mesh::Clip;
use anyhow::Result;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

pub const SCHEMA_VERSION: u32 = 1;
pub const MANIFEST_FILE: &str = "duerer_incremental.json";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChunkRecord {
    pub last_update: i64,
    pub inhabited_time: i64,
    pub data_hash: u64,
    pub empty: bool,
    pub quads: usize,
    pub y_min: i32,
    pub y_max: i32,
    pub lod_sel: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TileRecord {
    pub y0: i32,
    pub y1: i32,
    pub chunks: Vec<(i32, i32, usize)>,
}

#[derive(Clone, Debug)]
pub struct Manifest {
    pub schema_version: u32,
    pub options_fingerprint: String,
    pub chunks: BTreeMap<(i32, i32), ChunkRecord>,
    pub tiles: BTreeMap<(i32, i32), TileRecord>,
}

impl Manifest {
    pub fn new(options_fingerprint: String) -> Self {
        Self { schema_version: SCHEMA_VERSION, options_fingerprint, chunks: BTreeMap::new(), tiles: BTreeMap::new() }
    }

    pub fn load(out_dir: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(out_dir.join(MANIFEST_FILE)).ok()?;
        let root: Value = serde_json::from_str(&text).ok()?;
        let schema_version = root.get("schema_version")?.as_u64()? as u32;
        if schema_version != SCHEMA_VERSION {
            return None;
        }
        let options_fingerprint = root.get("options_fingerprint")?.as_str()?.to_string();
        let mut chunks = BTreeMap::new();
        if let Some(obj) = root.get("chunks").and_then(Value::as_object) {
            for (k, v) in obj {
                let Some((xs, zs)) = k.split_once(',') else { continue };
                let (Ok(cx), Ok(cz)) = (xs.parse::<i32>(), zs.parse::<i32>()) else { continue };
                let Some(last_update) = v.get("last_update").and_then(Value::as_i64) else { continue };
                let Some(inhabited_time) = v.get("inhabited_time").and_then(Value::as_i64) else { continue };
                let Some(data_hash) = v.get("data_hash").and_then(Value::as_u64) else { continue };
                let empty = v.get("empty").and_then(Value::as_bool).unwrap_or(false);
                let quads = v.get("quads").and_then(Value::as_u64).unwrap_or(0) as usize;
                let y_min = v.get("y_min").and_then(Value::as_i64).unwrap_or(0) as i32;
                let y_max = v.get("y_max").and_then(Value::as_i64).unwrap_or(0) as i32;
                let lod_sel = v.get("lod_sel").and_then(Value::as_u64).unwrap_or(0) as usize;
                chunks.insert((cx, cz), ChunkRecord { last_update, inhabited_time, data_hash, empty, quads, y_min, y_max, lod_sel });
            }
        }
        let mut tiles = BTreeMap::new();
        if let Some(obj) = root.get("tiles").and_then(Value::as_object) {
            for (k, v) in obj {
                let Some((xs, zs)) = k.split_once(',') else { continue };
                let (Ok(tx), Ok(tz)) = (xs.parse::<i32>(), zs.parse::<i32>()) else { continue };
                let y0 = v.get("y0").and_then(Value::as_i64).unwrap_or(0) as i32;
                let y1 = v.get("y1").and_then(Value::as_i64).unwrap_or(0) as i32;
                let mut tchunks = Vec::new();
                if let Some(arr) = v.get("chunks").and_then(Value::as_array) {
                    for item in arr {
                        if let Some(a) = item.as_array()
                            && a.len() >= 3
                            && let (Some(cx), Some(cz), Some(sel)) = (a[0].as_i64(), a[1].as_i64(), a[2].as_i64())
                        {
                            tchunks.push((cx as i32, cz as i32, sel as usize));
                        }
                    }
                }
                tiles.insert((tx, tz), TileRecord { y0, y1, chunks: tchunks });
            }
        }
        Some(Manifest { schema_version, options_fingerprint, chunks, tiles })
    }

    pub fn save(&self, out_dir: &Path) -> Result<()> {
        let mut chunks_obj = serde_json::Map::new();
        for ((cx, cz), r) in &self.chunks {
            chunks_obj.insert(
                format!("{cx},{cz}"),
                serde_json::json!({
                    "last_update": r.last_update,
                    "inhabited_time": r.inhabited_time,
                    "data_hash": r.data_hash,
                    "empty": r.empty,
                    "quads": r.quads,
                    "y_min": r.y_min,
                    "y_max": r.y_max,
                    "lod_sel": r.lod_sel,
                }),
            );
        }
        let mut tiles_obj = serde_json::Map::new();
        for ((tx, tz), t) in &self.tiles {
            let cs: Vec<[i64; 3]> = t.chunks.iter().map(|&(cx, cz, sel)| [cx as i64, cz as i64, sel as i64]).collect();
            tiles_obj.insert(format!("{tx},{tz}"), serde_json::json!({ "y0": t.y0, "y1": t.y1, "chunks": cs }));
        }
        let root = serde_json::json!({
            "schema_version": self.schema_version,
            "options_fingerprint": self.options_fingerprint,
            "chunks": chunks_obj,
            "tiles": tiles_obj,
        });
        std::fs::write(out_dir.join(MANIFEST_FILE), serde_json::to_string_pretty(&root)?)?;
        Ok(())
    }
}

pub fn chunk_matches(col: &ChunkColumn, rec: &ChunkRecord) -> bool {
    col.last_update == rec.last_update && col.inhabited_time == rec.inhabited_time && col.data_hash == rec.data_hash
}

/// Check whether a non-LOD chunk can be reused from a previous incremental export.
pub fn can_reuse_chunk(prev: Option<&Manifest>, fingerprint: &str, col: &ChunkColumn, layer_path: &Path) -> Option<ChunkRecord> {
    let m = prev?;
    if m.options_fingerprint != fingerprint {
        return None;
    }
    let rec = m.chunks.get(&(col.cx, col.cz))?;
    if !chunk_matches(col, rec) {
        return None;
    }
    if !rec.empty && !layer_path.is_file() {
        return None;
    }
    Some(rec.clone())
}

/// Check whether an entire LOD tile `(tx, tz)` has zero dirty chunks and its tile file exists.
pub fn can_reuse_tile(prev: Option<&Manifest>, fingerprint: &str, tx: i32, tz: i32, tile_chunks: &[&ChunkColumn], tile_path: &Path) -> Option<TileRecord> {
    let m = prev?;
    if m.options_fingerprint != fingerprint {
        return None;
    }
    if !tile_path.is_file() {
        return None;
    }
    let trec = m.tiles.get(&(tx, tz))?;
    for c in tile_chunks {
        let rec = m.chunks.get(&(c.cx, c.cz))?;
        if !chunk_matches(c, rec) {
            return None;
        }
    }
    Some(trec.clone())
}

pub struct FingerprintInput<'a> {
    pub world: &'a Path,
    pub resourcepacks: &'a [std::path::PathBuf],
    pub client_jar: Option<&'a Path>,
    pub no_textures: bool,
    pub region: Option<Clip>,
    pub dimension: &'a str,
    pub cave_cull: bool,
    pub seed_walls: bool,
    pub closed_edges: bool,
    pub water_opacity: f32,
    pub format_ext: &'a str,
    pub greedy: bool,
    pub biome_tint: bool,
    pub biome_blend: i32,
    pub tint_step: u8,
    pub light_strength: f32,
    pub emission: bool,
    pub lod: bool,
    pub lod_center: Option<(i32, i32)>,
    pub lod_distances: [f32; 3],
    pub texture_scale: u32,
    pub viewer_cache: bool,
    pub cache_only: bool,
    pub lod_splats: bool,
    pub pbr: bool,
    pub pbr_emission: f32,
    pub materialx: bool,
    pub usd_lights: bool,
}

/// Deterministic fingerprint of export options, intentionally excluding `--incremental` and `--threads`.
pub fn options_fingerprint(inp: &FingerprintInput<'_>) -> String {
    let mut h = 0xcbf29ce484222325u64;
    let feed_bytes = |h: &mut u64, b: &[u8]| {
        for &x in b {
            *h ^= x as u64;
            *h = h.wrapping_mul(0x100000001b3);
        }
        *h ^= 0xff;
        *h = h.wrapping_mul(0x100000001b3);
    };
    let feed_str = |h: &mut u64, s: &str| feed_bytes(h, s.as_bytes());
    let feed_bool = |h: &mut u64, v: bool| feed_bytes(h, &[v as u8]);
    let feed_i32 = |h: &mut u64, v: i32| feed_bytes(h, &v.to_le_bytes());
    let feed_u32 = |h: &mut u64, v: u32| feed_bytes(h, &v.to_le_bytes());
    let feed_f32 = |h: &mut u64, v: f32| feed_bytes(h, &v.to_bits().to_le_bytes());

    feed_str(&mut h, &inp.world.to_string_lossy());
    feed_u32(&mut h, inp.resourcepacks.len() as u32);
    for p in inp.resourcepacks {
        feed_str(&mut h, &p.to_string_lossy());
    }
    feed_str(&mut h, &inp.client_jar.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default());
    feed_bool(&mut h, inp.no_textures);
    if let Some(c) = inp.region {
        feed_bool(&mut h, true);
        feed_i32(&mut h, c.x1);
        feed_i32(&mut h, c.z1);
        feed_i32(&mut h, c.x2);
        feed_i32(&mut h, c.z2);
    } else {
        feed_bool(&mut h, false);
    }
    feed_str(&mut h, inp.dimension);
    feed_bool(&mut h, inp.cave_cull);
    feed_bool(&mut h, inp.seed_walls);
    feed_bool(&mut h, inp.closed_edges);
    feed_f32(&mut h, inp.water_opacity);
    feed_str(&mut h, inp.format_ext);
    feed_bool(&mut h, inp.greedy);
    feed_bool(&mut h, inp.biome_tint);
    feed_i32(&mut h, inp.biome_blend);
    feed_u32(&mut h, inp.tint_step as u32);
    feed_f32(&mut h, inp.light_strength);
    feed_bool(&mut h, inp.emission);
    feed_bool(&mut h, inp.lod);
    if let Some((lx, lz)) = inp.lod_center {
        feed_bool(&mut h, true);
        feed_i32(&mut h, lx);
        feed_i32(&mut h, lz);
    } else {
        feed_bool(&mut h, false);
    }
    for d in inp.lod_distances {
        feed_f32(&mut h, d);
    }
    feed_u32(&mut h, inp.texture_scale);
    feed_bool(&mut h, inp.viewer_cache);
    feed_bool(&mut h, inp.cache_only);
    feed_bool(&mut h, inp.lod_splats);
    feed_bool(&mut h, inp.pbr);
    feed_f32(&mut h, inp.pbr_emission);
    feed_bool(&mut h, inp.materialx);
    feed_bool(&mut h, inp.usd_lights);
    format!("{h:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn sample_col(cx: i32, cz: i32, lu: i64, it: i64, hash: u64) -> ChunkColumn {
        ChunkColumn {
            data_version: 4790,
            cx,
            cz,
            sections: vec![],
            status: "minecraft:full".into(),
            block_entities: 0,
            block_entity_tags: vec![],
            biomes: vec![],
            last_update: lu,
            inhabited_time: it,
            data_hash: hash,
        }
    }

    fn base_fp<'a>(world: &'a Path, greedy: bool) -> FingerprintInput<'a> {
        FingerprintInput {
            world,
            resourcepacks: &[],
            client_jar: None,
            no_textures: false,
            region: Some(Clip { x1: 0, z1: 0, x2: 31, z2: 31 }),
            dimension: "overworld",
            cave_cull: true,
            seed_walls: true,
            closed_edges: true,
            water_opacity: 0.85,
            format_ext: "usdc",
            greedy,
            biome_tint: true,
            biome_blend: 2,
            tint_step: 8,
            light_strength: 4.0,
            emission: true,
            lod: false,
            lod_center: None,
            lod_distances: [256.0, 512.0, 1024.0],
            texture_scale: 1,
            viewer_cache: false,
            cache_only: false,
            lod_splats: false,
            pbr: true,
            pbr_emission: 1.0,
            materialx: true,
            usd_lights: false,
        }
    }

    #[test]
    fn fingerprint_detects_option_changes() {
        let w = PathBuf::from("world");
        let a = options_fingerprint(&base_fp(&w, true));
        let b = options_fingerprint(&base_fp(&w, true));
        let c = options_fingerprint(&base_fp(&w, false));
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn manifest_roundtrip_and_reuse_checks() {
        let dir = std::env::temp_dir().join(format!("duerer_inc_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("chunks")).unwrap();
        let fp = options_fingerprint(&base_fp(&dir, true));
        let mut m = Manifest::new(fp.clone());
        m.chunks.insert((0, 0), ChunkRecord { last_update: 100, inhabited_time: 50, data_hash: 0xdeadbeef, empty: false, quads: 12, y_min: 0, y_max: 64, lod_sel: 0 });
        m.tiles.insert((0, 0), TileRecord { y0: 0, y1: 64, chunks: vec![(0, 0, 0)] });
        m.save(&dir).unwrap();

        let loaded = Manifest::load(&dir).unwrap();
        assert_eq!(loaded.options_fingerprint, fp);
        let col = sample_col(0, 0, 100, 50, 0xdeadbeef);
        let layer = dir.join("chunks/c.0.0.usdc");
        // Missing layer file -> dirty
        assert!(can_reuse_chunk(Some(&loaded), &fp, &col, &layer).is_none());
        std::fs::write(&layer, b"usdc").unwrap();
        // Present layer + matching hashes -> clean
        assert!(can_reuse_chunk(Some(&loaded), &fp, &col, &layer).is_some());
        // Changed LastUpdate -> dirty
        assert!(can_reuse_chunk(Some(&loaded), &fp, &sample_col(0, 0, 101, 50, 0xdeadbeef), &layer).is_none());
        // Changed data_hash -> dirty
        assert!(can_reuse_chunk(Some(&loaded), &fp, &sample_col(0, 0, 100, 50, 0xfeedface), &layer).is_none());
        // Changed options fingerprint -> dirty
        assert!(can_reuse_chunk(Some(&loaded), "other_fp", &col, &layer).is_none());

        // Tile reuse check
        let tile = dir.join("t.0.0.usdc");
        assert!(can_reuse_tile(Some(&loaded), &fp, 0, 0, &[&col], &tile).is_none());
        std::fs::write(&tile, b"tile").unwrap();
        assert!(can_reuse_tile(Some(&loaded), &fp, 0, 0, &[&col], &tile).is_some());
        let dirty_col = sample_col(0, 0, 100, 51, 0xdeadbeef);
        assert!(can_reuse_tile(Some(&loaded), &fp, 0, 0, &[&dirty_col], &tile).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
