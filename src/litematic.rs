//! Litematica `.litematic` schematic reader -> synthetic Anvil `ChunkColumn`s.
//!
//! Parses gzip-compressed NBT (`Metadata`, `Regions` with `Position`, `Size`,
//! `BlockStatePalette`, bit-packed `BlockStates` long array, and `TileEntities`)
//! and converts regions into standard 16x16x16 chunk sections fed into the main
//! export pipeline.

use crate::anvil::{ChunkColumn, SectionBlocks, hash_chunk_data};
use crate::nbt::{self, Tag};
use crate::registry::{AIR, BlockState, Registry};
use anyhow::{Context, Result, anyhow, bail};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

#[derive(Clone, Debug)]
pub struct SchematicMetadata {
    pub name: String,
    pub author: String,
    pub description: String,
    pub enclosing_size: [i32; 3],
    pub minecraft_data_version: i32,
    pub version: i32,
}

#[derive(Clone, Debug)]
pub struct SchematicRegion {
    pub name: String,
    pub min_corner: [i32; 3],
    pub abs_size: [i32; 3],
    pub palette: Vec<BlockState>,
    pub block_indices: Vec<u16>,
    pub tile_entities: Vec<Tag>,
}

#[derive(Clone, Debug)]
pub struct Litematic {
    pub metadata: SchematicMetadata,
    pub regions: Vec<SchematicRegion>,
}

/// Bit width in Litematica `LitematicaBitArray`: `max(2, ceil(log2(palette_len)))`.
pub fn litematic_bits(palette_len: usize) -> u32 {
    if palette_len <= 1 { 2 } else { (usize::BITS - (palette_len - 1).leading_zeros()).max(2) }
}

/// Unpack `count` entries from Litematica's tightly bit-packed `LongArray` (entries may span `i64` boundaries).
pub fn unpack_litematic_bits(data: &[i64], bits: u32, count: usize) -> Result<Vec<u16>> {
    if bits == 0 || bits > 16 {
        bail!("litematic: invalid bit width {bits}");
    }
    let mask = (1u64 << bits) - 1;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let start_bit = i * bits as usize;
        let start_long = start_bit >> 6;
        let bit_off = (start_bit & 63) as u32;
        let end_long = (start_bit + bits as usize - 1) >> 6;
        if end_long >= data.len() {
            bail!("litematic: BlockStates array too short ({} longs, needed index {end_long})", data.len());
        }
        let lo = data[start_long] as u64;
        let v = if start_long == end_long {
            (lo >> bit_off) & mask
        } else {
            let hi = data[end_long] as u64;
            ((lo >> bit_off) | (hi << (64 - bit_off))) & mask
        };
        out.push(v as u16);
    }
    Ok(out)
}

fn read_xyz(tag: &Tag) -> Result<[i32; 3]> {
    let x = tag.get("x").and_then(Tag::as_i32).ok_or_else(|| anyhow!("missing x"))?;
    let y = tag.get("y").and_then(Tag::as_i32).ok_or_else(|| anyhow!("missing y"))?;
    let z = tag.get("z").and_then(Tag::as_i32).ok_or_else(|| anyhow!("missing z"))?;
    Ok([x, y, z])
}

fn parse_palette_entry(t: &Tag) -> Result<BlockState> {
    let name = t.get("Name").and_then(Tag::as_str).ok_or_else(|| anyhow!("litematic palette entry missing Name"))?;
    let mut props = Vec::new();
    if let Some(p) = t.get("Properties").and_then(Tag::as_compound) {
        for (k, v) in p {
            props.push((k.clone(), v.as_str().unwrap_or("").to_string()));
        }
    }
    Ok(BlockState { name: name.to_string(), props })
}

fn shift_tile_entity(tag: &Tag, min_corner: [i32; 3]) -> Tag {
    let Some(fields) = tag.as_compound() else { return tag.clone() };
    let mut out = Vec::with_capacity(fields.len());
    for (k, v) in fields {
        let nv = match k.as_str() {
            "x" => Tag::Int(v.as_i32().unwrap_or(0) + min_corner[0]),
            "y" => Tag::Int(v.as_i32().unwrap_or(0) + min_corner[1]),
            "z" => Tag::Int(v.as_i32().unwrap_or(0) + min_corner[2]),
            _ => v.clone(),
        };
        out.push((k.clone(), nv));
    }
    Tag::Compound(out)
}

impl Litematic {
    pub fn load(path: &Path) -> Result<Self> {
        let root = nbt::parse_gzip_file(path).with_context(|| format!("reading litematic {}", path.display()))?;
        Self::from_nbt(&root)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let root = nbt::parse(bytes)?;
        Self::from_nbt(&root)
    }

    pub fn from_nbt(root: &Tag) -> Result<Self> {
        let meta_tag = root.get("Metadata");
        let name = meta_tag.and_then(|m| m.get("Name")).and_then(Tag::as_str).unwrap_or("Schematic").to_string();
        let author = meta_tag.and_then(|m| m.get("Author")).and_then(Tag::as_str).unwrap_or("").to_string();
        let description = meta_tag.and_then(|m| m.get("Description")).and_then(Tag::as_str).unwrap_or("").to_string();
        let enclosing_size = meta_tag.and_then(|m| m.get("EnclosingSize")).and_then(|t| read_xyz(t).ok()).unwrap_or([0, 0, 0]);
        let minecraft_data_version = root.get("MinecraftDataVersion").and_then(Tag::as_i32).unwrap_or(0);
        let version = root.get("Version").and_then(Tag::as_i32).unwrap_or(0);

        let regions_tag = root.get("Regions").and_then(Tag::as_compound).ok_or_else(|| anyhow!("litematic missing Regions compound"))?;
        let mut regions = Vec::with_capacity(regions_tag.len());
        for (rname, rtag) in regions_tag {
            let pos = rtag.get("Position").ok_or_else(|| anyhow!("region {rname} missing Position"))?;
            let pos = read_xyz(pos)?;
            let size_tag = rtag.get("Size").ok_or_else(|| anyhow!("region {rname} missing Size"))?;
            let size = read_xyz(size_tag)?;
            let min_corner = [
                if size[0] >= 0 { pos[0] } else { pos[0] + size[0] + 1 },
                if size[1] >= 0 { pos[1] } else { pos[1] + size[1] + 1 },
                if size[2] >= 0 { pos[2] } else { pos[2] + size[2] + 1 },
            ];
            let abs_size = [size[0].abs(), size[1].abs(), size[2].abs()];
            let count = (abs_size[0] as usize) * (abs_size[1] as usize) * (abs_size[2] as usize);

            let pal_list = rtag.get("BlockStatePalette").and_then(Tag::as_list).ok_or_else(|| anyhow!("region {rname} missing BlockStatePalette"))?;
            let palette: Vec<BlockState> = pal_list.iter().map(parse_palette_entry).collect::<Result<_>>()?;
            let block_indices = if count == 0 || palette.is_empty() {
                vec![0u16; count]
            } else {
                let raw_states = rtag.get("BlockStates").and_then(Tag::as_long_array).ok_or_else(|| anyhow!("region {rname} missing BlockStates"))?;
                let bits = litematic_bits(palette.len());
                unpack_litematic_bits(raw_states, bits, count).with_context(|| format!("region {rname}"))?
            };

            let tile_entities = rtag.get("TileEntities").and_then(Tag::as_list).map(|l| l.iter().map(|t| shift_tile_entity(t, min_corner)).collect()).unwrap_or_default();

            regions.push(SchematicRegion { name: rname.clone(), min_corner, abs_size, palette, block_indices, tile_entities });
        }

        Ok(Litematic { metadata: SchematicMetadata { name, author, description, enclosing_size, minecraft_data_version, version }, regions })
    }

    /// World-space bounding box `(min_xyz, max_xyz)` inclusive, or `None` if empty.
    pub fn bounds(&self) -> Option<([i32; 3], [i32; 3])> {
        let (mut lo, mut hi) = ([i32::MAX; 3], [i32::MIN; 3]);
        let mut any = false;
        for r in &self.regions {
            if r.abs_size[0] <= 0 || r.abs_size[1] <= 0 || r.abs_size[2] <= 0 {
                continue;
            }
            any = true;
            for i in 0..3 {
                lo[i] = lo[i].min(r.min_corner[i]);
                hi[i] = hi[i].max(r.min_corner[i] + r.abs_size[i] - 1);
            }
        }
        any.then_some((lo, hi))
    }

    /// Convert schematic regions into synthetic `ChunkColumn`s compatible with `Tile` and `export::run`.
    pub fn to_chunks(&self, reg: &Registry) -> Vec<ChunkColumn> {
        let plains = reg.intern_biome("minecraft:plains");
        let mut chunk_secs: BTreeMap<(i32, i32), BTreeMap<i32, Box<[u16; 4096]>>> = BTreeMap::new();
        let mut chunk_tes: HashMap<(i32, i32), Vec<Tag>> = HashMap::new();

        for r in &self.regions {
            let gids: Vec<u16> = r.palette.iter().map(|bs| reg.intern(bs.clone())).collect();
            let (sx, sy, sz) = (r.abs_size[0] as usize, r.abs_size[1] as usize, r.abs_size[2] as usize);
            for ly in 0..sy {
                let wy = r.min_corner[1] + ly as i32;
                let sec_y = wy.div_euclid(16);
                let in_sec_y = wy.rem_euclid(16) as usize;
                for lz in 0..sz {
                    let wz = r.min_corner[2] + lz as i32;
                    let cz = wz.div_euclid(16);
                    let in_sec_z = wz.rem_euclid(16) as usize;
                    for lx in 0..sx {
                        let idx = (ly * sz + lz) * sx + lx;
                        let pal_i = r.block_indices[idx] as usize;
                        let gid = gids.get(pal_i).copied().unwrap_or(AIR);
                        if gid == AIR {
                            continue;
                        }
                        let wx = r.min_corner[0] + lx as i32;
                        let cx = wx.div_euclid(16);
                        let in_sec_x = wx.rem_euclid(16) as usize;
                        let sec_map = chunk_secs.entry((cx, cz)).or_default();
                        let arr = sec_map.entry(sec_y).or_insert_with(|| Box::new([AIR; 4096]));
                        arr[in_sec_y * 256 + in_sec_z * 16 + in_sec_x] = gid;
                    }
                }
            }
            for te in &r.tile_entities {
                let (Some(wx), Some(wz)) = (te.get("x").and_then(Tag::as_i32), te.get("z").and_then(Tag::as_i32)) else { continue };
                let (cx, cz) = (wx.div_euclid(16), wz.div_euclid(16));
                chunk_tes.entry((cx, cz)).or_default().push(te.clone());
            }
        }

        // Ensure chunks that only contain tile entities or empty chunks within bounds still appear if needed
        for &(cx, cz) in chunk_tes.keys() {
            chunk_secs.entry((cx, cz)).or_default();
        }

        let mut out = Vec::with_capacity(chunk_secs.len());
        for ((cx, cz), sec_map) in chunk_secs {
            let mut sections = Vec::with_capacity(sec_map.len());
            let mut biomes = Vec::with_capacity(sec_map.len());
            for (sec_y, arr) in sec_map {
                let first = arr[0];
                let uniform = arr.iter().all(|&b| b == first);
                let sb = if uniform { SectionBlocks::Uniform(first) } else { SectionBlocks::Dense(arr) };
                if !matches!(sb, SectionBlocks::Uniform(AIR)) {
                    sections.push((sec_y, sb));
                }
                biomes.push((sec_y, [plains; 64]));
            }
            let block_entity_tags = chunk_tes.remove(&(cx, cz)).unwrap_or_default();
            let block_entities = block_entity_tags.len();
            let data_hash = hash_chunk_data(&sections, &biomes, block_entities);
            out.push(ChunkColumn {
                data_version: self.metadata.minecraft_data_version,
                cx,
                cz,
                sections,
                status: "minecraft:full".into(),
                block_entities,
                block_entity_tags,
                biomes,
                last_update: 0,
                inhabited_time: 0,
                data_hash,
            });
        }
        out
    }
}

pub fn is_litematic_path(path: &Path) -> bool {
    path.is_file() && path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("litematic"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nbt::tests::write_named;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::Write;

    fn pack_litematic_bits(vals: &[u16], bits: u32) -> Vec<i64> {
        let total_bits = vals.len() * bits as usize;
        let longs = total_bits.div_ceil(64);
        let mut out = vec![0u64; longs];
        for (i, &v) in vals.iter().enumerate() {
            let start_bit = i * bits as usize;
            let start_long = start_bit >> 6;
            let bit_off = (start_bit & 63) as u32;
            out[start_long] |= (v as u64) << bit_off;
            if bit_off + bits > 64 {
                out[start_long + 1] |= (v as u64) >> (64 - bit_off);
            }
        }
        out.into_iter().map(|v| v as i64).collect()
    }

    #[test]
    fn spanning_bit_unpack_roundtrip() {
        for (palette_len, expected_bits) in [(1, 2), (2, 2), (4, 2), (5, 3), (32, 5), (65, 7)] {
            assert_eq!(litematic_bits(palette_len), expected_bits);
            let count = 137;
            let vals: Vec<u16> = (0..count).map(|i| (i % palette_len.max(1)) as u16).collect();
            let packed = pack_litematic_bits(&vals, expected_bits);
            let unpacked = unpack_litematic_bits(&packed, expected_bits, count).unwrap();
            assert_eq!(unpacked, vals);
        }
    }

    #[test]
    fn parse_synthetic_litematic_with_negative_size_and_tile_entity() {
        // Region "neg": Position (10, 5, 20), Size (-3, 2, -2) -> min_corner = (8, 5, 19), abs_size = (3, 2, 2)
        // Palette has 5 entries -> bits = 3 (spans 64-bit boundary easily with 12 blocks).
        let pal = Tag::List(vec![
            Tag::Compound(vec![("Name".into(), Tag::String("minecraft:air".into()))]),
            Tag::Compound(vec![("Name".into(), Tag::String("minecraft:stone".into()))]),
            Tag::Compound(vec![("Name".into(), Tag::String("minecraft:oak_sign".into()))]),
            Tag::Compound(vec![("Name".into(), Tag::String("minecraft:glass".into()))]),
            Tag::Compound(vec![("Name".into(), Tag::String("minecraft:gold_block".into()))]),
        ]);
        // 3 * 2 * 2 = 12 blocks; index = (y * 2 + z) * 3 + x
        let mut vals = vec![0u16; 12];
        vals[0] = 1; // (0,0,0) -> world (8, 5, 19) stone
        vals[2] = 4; // (2,0,0) -> world (10, 5, 19) gold_block
        vals[(2 + 1) * 3 + 1] = 2; // (1,1,1) -> world (9, 6, 20) oak_sign
        let packed = pack_litematic_bits(&vals, 3);
        let te = Tag::Compound(vec![("id".into(), Tag::String("minecraft:sign".into())), ("x".into(), Tag::Int(1)), ("y".into(), Tag::Int(1)), ("z".into(), Tag::Int(1))]);
        let region_tag = Tag::Compound(vec![
            ("Position".into(), Tag::Compound(vec![("x".into(), Tag::Int(10)), ("y".into(), Tag::Int(5)), ("z".into(), Tag::Int(20))])),
            ("Size".into(), Tag::Compound(vec![("x".into(), Tag::Int(-3)), ("y".into(), Tag::Int(2)), ("z".into(), Tag::Int(-2))])),
            ("BlockStatePalette".into(), pal),
            ("BlockStates".into(), Tag::LongArray(packed)),
            ("TileEntities".into(), Tag::List(vec![te])),
        ]);
        let root = Tag::Compound(vec![
            ("MinecraftDataVersion".into(), Tag::Int(4790)),
            ("Version".into(), Tag::Int(7)),
            (
                "Metadata".into(),
                Tag::Compound(vec![
                    ("Name".into(), Tag::String("TestBuild".into())),
                    ("Author".into(), Tag::String("Duerer".into())),
                    ("Description".into(), Tag::String("Unit test fixture".into())),
                    ("EnclosingSize".into(), Tag::Compound(vec![("x".into(), Tag::Int(3)), ("y".into(), Tag::Int(2)), ("z".into(), Tag::Int(2))])),
                ]),
            ),
            ("Regions".into(), Tag::Compound(vec![("neg".into(), region_tag)])),
        ]);

        let mut raw = Vec::new();
        write_named(&mut raw, "", &root);
        let path = std::env::temp_dir().join(format!("duerer_test_{}.litematic", std::process::id()));
        let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
        gz.write_all(&raw).unwrap();
        std::fs::write(&path, gz.finish().unwrap()).unwrap();

        let lit = Litematic::load(&path).unwrap();
        assert_eq!(lit.metadata.name, "TestBuild");
        assert_eq!(lit.metadata.minecraft_data_version, 4790);
        assert_eq!(lit.bounds(), Some(([8, 5, 19], [10, 6, 20])));

        let reg = Registry::new();
        let chunks = lit.to_chunks(&reg);
        // x=8..10 -> cx=0; z=19..20 -> cz=1
        assert_eq!(chunks.len(), 1);
        let c = &chunks[0];
        assert_eq!((c.cx, c.cz), (0, 1));
        assert_eq!(reg.get(c.get(8, 5, 3)).name, "minecraft:stone"); // local z = 19 - 16 = 3
        assert_eq!(reg.get(c.get(10, 5, 3)).name, "minecraft:gold_block");
        assert_eq!(reg.get(c.get(9, 6, 4)).name, "minecraft:oak_sign");
        assert_eq!(c.block_entities, 1);
        assert_eq!(c.block_entity_tags[0].get("x").and_then(Tag::as_i32), Some(9));
        assert_eq!(c.block_entity_tags[0].get("y").and_then(Tag::as_i32), Some(6));
        assert_eq!(c.block_entity_tags[0].get("z").and_then(Tag::as_i32), Some(20));

        let _ = std::fs::remove_file(&path);
    }
}
