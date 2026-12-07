//! Anvil region files (`r.X.Z.mca`) and 1.18+ chunk sections.

use crate::nbt::{self, Tag};
use crate::registry::{AIR, BlockState, Registry};
use anyhow::{Context, Result, anyhow, bail};
use std::io::Read;
use std::path::{Path, PathBuf};

pub struct RegionFile {
    pub path: PathBuf,
    data: Vec<u8>,
}

impl RegionFile {
    pub fn open(path: &Path) -> Result<Self> {
        let data = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        Ok(RegionFile { path: path.to_path_buf(), data })
    }

    #[cfg(test)] // test helper
    pub fn from_bytes(path: PathBuf, data: Vec<u8>) -> Self {
        RegionFile { path, data }
    }

    /// Does the header list a chunk at local coords (0..32)?
    pub fn has_chunk(&self, lx: usize, lz: usize) -> bool {
        let i = (lx + lz * 32) * 4;
        self.data.len() >= 8192 && self.data[i..i + 3] != [0, 0, 0]
    }

    /// Raw decompressed chunk NBT bytes, or None if the chunk is absent.
    pub fn chunk_bytes(&self, lx: usize, lz: usize) -> Result<Option<Vec<u8>>> {
        if self.data.len() < 8192 {
            return Ok(None); // empty / truncated region file
        }
        let i = (lx + lz * 32) * 4;
        let off = u32::from_be_bytes([0, self.data[i], self.data[i + 1], self.data[i + 2]]) as usize;
        if off == 0 {
            return Ok(None);
        }
        let p = off * 4096;
        if p + 5 > self.data.len() {
            bail!("chunk ({lx},{lz}) offset beyond end of {}", self.path.display());
        }
        let len = u32::from_be_bytes(self.data[p..p + 4].try_into().unwrap()) as usize;
        let ctype = self.data[p + 4];
        if len == 0 {
            return Ok(None);
        }
        let payload: Vec<u8>;
        let raw: &[u8] = if ctype & 0x80 != 0 {
            // External chunk file c.X.Z.mcc next to the region file.
            let (rx, rz) = parse_region_name(&self.path).ok_or_else(|| anyhow!("bad region name"))?;
            let cx = rx * 32 + lx as i32;
            let cz = rz * 32 + lz as i32;
            let ext = self.path.with_file_name(format!("c.{cx}.{cz}.mcc"));
            payload = std::fs::read(&ext).with_context(|| format!("reading {}", ext.display()))?;
            &payload
        } else {
            if p + 4 + len > self.data.len() {
                bail!("chunk ({lx},{lz}) length beyond end of {}", self.path.display());
            }
            &self.data[p + 5..p + 4 + len]
        };
        Ok(Some(decompress(ctype & 0x7f, raw)?))
    }
}

pub fn decompress(ctype: u8, raw: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(raw.len() * 4);
    match ctype {
        1 => {
            flate2::read::GzDecoder::new(raw).read_to_end(&mut out)?;
        }
        2 => {
            flate2::read::ZlibDecoder::new(raw).read_to_end(&mut out)?;
        }
        3 => out.extend_from_slice(raw),
        4 => out = decompress_java_lz4(raw)?,
        t => bail!("unsupported chunk compression type {t}"),
    }
    Ok(out)
}

/// Decoder for the `LZ4BlockOutputStream` framing used by Minecraft (lz4-java).
/// Untested against real worlds (the example world only uses zlib).
fn decompress_java_lz4(mut raw: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    while raw.len() >= 21 {
        if &raw[..8] != b"LZ4Block" {
            bail!("LZ4: bad block magic");
        }
        let token = raw[8];
        let clen = u32::from_le_bytes(raw[9..13].try_into().unwrap()) as usize;
        let dlen = u32::from_le_bytes(raw[13..17].try_into().unwrap()) as usize;
        raw = &raw[21..];
        if dlen == 0 {
            break; // end mark
        }
        if raw.len() < clen {
            bail!("LZ4: truncated block");
        }
        match token & 0xF0 {
            0x10 => out.extend_from_slice(&raw[..clen]),
            0x20 => out.extend(lz4_flex::block::decompress(&raw[..clen], dlen).map_err(|e| anyhow!("LZ4: {e}"))?),
            m => bail!("LZ4: unknown method {m:#x}"),
        }
        raw = &raw[clen..];
    }
    Ok(out)
}

pub fn parse_region_name(path: &Path) -> Option<(i32, i32)> {
    let n = path.file_name()?.to_str()?;
    let mut it = n.strip_prefix("r.")?.strip_suffix(".mca")?.split('.');
    let x = it.next()?.parse().ok()?;
    let z = it.next()?.parse().ok()?;
    Some((x, z))
}

/// Number of bits per entry used by 1.16+ packed palette arrays.
pub fn bits_for_palette(len: usize, min_bits: u32) -> u32 {
    if len <= 1 {
        return 0;
    }
    let need = usize::BITS - (len - 1).leading_zeros();
    need.max(min_bits)
}

/// Unpack `count` palette indices from 1.16+ packed longs (entries never span longs).
pub fn unpack_indices(data: &[i64], bits: u32, count: usize, out: &mut [u16]) -> Result<()> {
    if bits == 0 || bits > 16 {
        bail!("invalid bit width {bits}");
    }
    let per_long = (64 / bits) as usize;
    let needed = count.div_ceil(per_long);
    if data.len() < needed {
        bail!("packed array too short: {} longs, need {needed} ({bits} bits)", data.len());
    }
    let mask = (1u64 << bits) - 1;
    let mut i = 0;
    'outer: for &l in data.iter().take(needed) {
        let mut v = l as u64;
        for _ in 0..per_long {
            if i >= count {
                break 'outer;
            }
            out[i] = (v & mask) as u16;
            v >>= bits;
            i += 1;
        }
    }
    Ok(())
}

/// One 16³ section, with block states already mapped to global registry ids.
#[derive(Clone)]
pub enum SectionBlocks {
    Uniform(u16),
    /// 4096 global ids, index = y*256 + z*16 + x.
    Dense(Box<[u16; 4096]>),
}

pub struct ChunkColumn {
    /// DataVersion of the chunk (read by the real-world test; old chunks are skipped by status).
    #[cfg_attr(not(test), allow(dead_code))]
    pub data_version: i32,
    pub cx: i32,
    pub cz: i32,
    /// (section Y, blocks)
    pub sections: Vec<(i32, SectionBlocks)>,
    pub status: String,
    /// Count of block entities.
    pub block_entities: usize,
    /// Block entity NBT compounds (id, x, y, z, …) for the entity renderer.
    pub block_entity_tags: Vec<Tag>,
    /// (section Y, 4x4x4 biome ids, index = y*16 + z*4 + x)
    pub biomes: Vec<(i32, [u16; 64])>,
    pub last_update: i64,
    pub inhabited_time: i64,
    pub data_hash: u64,
}

impl ChunkColumn {
    #[cfg(test)] // test helper
    pub fn get(&self, x: usize, y: i32, z: usize) -> u16 {
        let sy = y.div_euclid(16);
        for (s, b) in &self.sections {
            if *s == sy {
                return match b {
                    SectionBlocks::Uniform(id) => *id,
                    SectionBlocks::Dense(a) => a[(y.rem_euclid(16) as usize) * 256 + z * 16 + x],
                };
            }
        }
        AIR
    }
    pub fn is_full(&self) -> bool {
        self.status == "minecraft:full" || self.status == "full"
    }
}

fn parse_block_state(t: &Tag) -> Result<BlockState> {
    let name = t.get("Name").and_then(|n| n.as_str()).ok_or_else(|| anyhow!("palette entry without Name"))?;
    let mut props = Vec::new();
    if let Some(p) = t.get("Properties").and_then(|p| p.as_compound()) {
        for (k, v) in p {
            props.push((k.clone(), v.as_str().unwrap_or("").to_string()));
        }
    }
    Ok(BlockState { name: name.to_string(), props })
}

/// Quick deterministic 64-bit FNV-1a hash over chunk sections, biomes, and block entities.
pub fn hash_chunk_data(sections: &[(i32, SectionBlocks)], biomes: &[(i32, [u16; 64])], block_entities: usize) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    let mix = |h: &mut u64, v: u64| {
        *h ^= v;
        *h = h.wrapping_mul(0x100000001b3);
    };
    mix(&mut h, sections.len() as u64);
    for (y, sec) in sections {
        mix(&mut h, *y as i64 as u64);
        match sec {
            SectionBlocks::Uniform(id) => {
                mix(&mut h, 1);
                mix(&mut h, *id as u64);
            }
            SectionBlocks::Dense(arr) => {
                mix(&mut h, 2);
                for chunk in arr.chunks_exact(4) {
                    let word = (chunk[0] as u64) | ((chunk[1] as u64) << 16) | ((chunk[2] as u64) << 32) | ((chunk[3] as u64) << 48);
                    mix(&mut h, word);
                }
            }
        }
    }
    mix(&mut h, biomes.len() as u64);
    for (y, b) in biomes {
        mix(&mut h, *y as i64 as u64);
        for chunk in b.chunks_exact(4) {
            let word = (chunk[0] as u64) | ((chunk[1] as u64) << 16) | ((chunk[2] as u64) << 32) | ((chunk[3] as u64) << 48);
            mix(&mut h, word);
        }
    }
    mix(&mut h, block_entities as u64);
    h
}

/// Parse 1.18+ chunk NBT into a column of sections with global state ids.
pub fn parse_chunk(root: &Tag, reg: &Registry) -> Result<ChunkColumn> {
    parse_chunk_at(root, reg, None)
}

/// Parse 1.18+ chunk NBT into a column, using optional `(cx, cz)` fallback if `xPos`/`zPos` are omitted.
pub fn parse_chunk_at(root: &Tag, reg: &Registry, fallback: Option<(i32, i32)>) -> Result<ChunkColumn> {
    if root.get("Level").is_some() {
        bail!("pre-1.18 chunk format (Level compound) is not supported");
    }
    let cx = root.get("xPos").and_then(Tag::as_i32).or_else(|| fallback.map(|f| f.0)).ok_or_else(|| anyhow!("missing xPos"))?;
    let cz = root.get("zPos").and_then(Tag::as_i32).or_else(|| fallback.map(|f| f.1)).ok_or_else(|| anyhow!("missing zPos"))?;
    let status = root.get("Status").and_then(Tag::as_str).unwrap_or("").to_string();
    let last_update = root.get("LastUpdate").and_then(Tag::as_i64).unwrap_or(0);
    let inhabited_time = root.get("InhabitedTime").and_then(Tag::as_i64).unwrap_or(0);
    let block_entity_tags: Vec<Tag> = root.get("block_entities").and_then(Tag::as_list).map(|l| l.to_vec()).unwrap_or_default();
    let block_entities = block_entity_tags.len();
    let mut sections = Vec::new();
    let mut biomes = Vec::new();
    let mut bidx = vec![0u16; 64];
    let mut idx = vec![0u16; 4096];
    if let Some(secs) = root.get("sections").and_then(Tag::as_list) {
        for s in secs {
            let Some(y) = s.get("Y").and_then(Tag::as_i32) else { continue };
            if let Some(bpal) = s.get("biomes").and_then(|b| b.get("palette")).and_then(Tag::as_list) {
                let ids: Vec<u16> = bpal.iter().map(|n| reg.intern_biome(n.as_str().unwrap_or(""))).collect();
                if !ids.is_empty() {
                    let mut cells = [ids[0]; 64];
                    if let (Some(data), true) = (s.get("biomes").and_then(|b| b.get("data")).and_then(Tag::as_long_array), ids.len() > 1) {
                        let bits = bits_for_palette(ids.len(), 1);
                        unpack_indices(data, bits, 64, &mut bidx).with_context(|| format!("chunk {cx},{cz} biomes {y}"))?;
                        for (c, &i) in cells.iter_mut().zip(bidx.iter()) {
                            *c = *ids.get(i as usize).unwrap_or(&0);
                        }
                    }
                    biomes.push((y, cells));
                }
            }
            let Some(bs) = s.get("block_states") else { continue };
            let Some(pal) = bs.get("palette").and_then(Tag::as_list) else { continue };
            if pal.is_empty() {
                continue;
            }
            let gids: Vec<u16> = pal.iter().map(|e| parse_block_state(e).map(|b| reg.intern(b))).collect::<Result<_>>()?;
            let blocks = match bs.get("data").and_then(Tag::as_long_array) {
                None => SectionBlocks::Uniform(gids[0]),
                Some(_) if gids.len() == 1 => SectionBlocks::Uniform(gids[0]),
                Some(data) => {
                    let bits = bits_for_palette(gids.len(), 4);
                    unpack_indices(data, bits, 4096, &mut idx).with_context(|| format!("chunk {cx},{cz} section {y}"))?;
                    let mut a = Box::new([0u16; 4096]);
                    for (o, &i) in a.iter_mut().zip(idx.iter()) {
                        *o = *gids.get(i as usize).unwrap_or(&AIR);
                    }
                    SectionBlocks::Dense(a)
                }
            };
            if matches!(blocks, SectionBlocks::Uniform(AIR)) {
                continue;
            }
            sections.push((y, blocks));
        }
    }
    sections.sort_by_key(|(y, _)| *y);
    let data_version = root.get("DataVersion").and_then(Tag::as_i32).unwrap_or(0);
    let data_hash = hash_chunk_data(&sections, &biomes, block_entities);
    Ok(ChunkColumn { cx, cz, sections, status, data_version, block_entities, block_entity_tags, biomes, last_update, inhabited_time, data_hash })
}

pub fn load_chunk(region: &RegionFile, lx: usize, lz: usize, reg: &Registry) -> Result<Option<ChunkColumn>> {
    let fallback = parse_region_name(&region.path).map(|(rx, rz)| (rx * 32 + lx as i32, rz * 32 + lz as i32));
    match region.chunk_bytes(lx, lz)? {
        None => Ok(None),
        Some(b) => Ok(Some(parse_chunk_at(&nbt::parse(&b)?, reg, fallback)?)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nbt::tests::write_named;

    fn pack(vals: &[u16], bits: u32) -> Vec<i64> {
        let per = (64 / bits) as usize;
        let mut out = vec![0u64; vals.len().div_ceil(per)];
        for (i, &v) in vals.iter().enumerate() {
            out[i / per] |= (v as u64) << ((i % per) as u32 * bits);
        }
        out.into_iter().map(|v| v as i64).collect()
    }

    #[test]
    fn bit_widths() {
        assert_eq!(bits_for_palette(1, 4), 0);
        assert_eq!(bits_for_palette(2, 4), 4);
        assert_eq!(bits_for_palette(16, 4), 4);
        assert_eq!(bits_for_palette(17, 4), 5);
        assert_eq!(bits_for_palette(32, 4), 5);
        assert_eq!(bits_for_palette(33, 4), 6);
        assert_eq!(bits_for_palette(4096, 4), 12);
    }

    #[test]
    fn unpack_roundtrip_all_widths() {
        for bits in 4..=15u32 {
            let max = (1u32 << bits) - 1;
            let vals: Vec<u16> = (0..4096u32).map(|i| ((u64::from(i) * 2654435761) % u64::from(max + 1)) as u16).collect();
            let packed = pack(&vals, bits);
            // The 1.16+ scheme wastes trailing bits for widths that don't divide 64.
            assert_eq!(packed.len(), 4096usize.div_ceil((64 / bits) as usize));
            let mut out = vec![0u16; 4096];
            unpack_indices(&packed, bits, 4096, &mut out).unwrap();
            assert_eq!(out, vals, "bits={bits}");
        }
    }

    #[test]
    fn unpack_uses_high_bit_of_long() {
        // A value occupying the sign bit of the i64 must decode correctly.
        let vals = vec![15u16; 4096];
        let packed = pack(&vals, 4);
        assert!(packed[0] < 0);
        let mut out = vec![0u16; 4096];
        unpack_indices(&packed, 4, 4096, &mut out).unwrap();
        assert!(out.iter().all(|&v| v == 15));
    }

    #[test]
    fn unpack_short_array_errors() {
        let mut out = vec![0u16; 4096];
        assert!(unpack_indices(&[0; 10], 5, 4096, &mut out).is_err());
    }

    #[test]
    fn region_name() {
        assert_eq!(parse_region_name(Path::new("/a/r.-1.-10.mca")), Some((-1, -10)));
        assert_eq!(parse_region_name(Path::new("r.3.4.mca")), Some((3, 4)));
        assert_eq!(parse_region_name(Path::new("r.3.mca")), None);
    }

    #[test]
    fn synthetic_chunk_in_synthetic_region() {
        // Build a chunk with one section where y==0 layer is stone, rest air.
        let mut vals = vec![0u16; 4096];
        for i in 0..256 {
            vals[i] = 1;
        }
        let pal = Tag::List(vec![
            Tag::Compound(vec![("Name".into(), Tag::String("minecraft:air".into()))]),
            Tag::Compound(vec![
                ("Name".into(), Tag::String("minecraft:stone".into())),
                ("Properties".into(), Tag::Compound(vec![("z".into(), Tag::String("1".into())), ("a".into(), Tag::String("2".into()))])),
            ]),
        ]);
        let sec = Tag::Compound(vec![
            ("Y".into(), Tag::Byte(-1)),
            ("block_states".into(), Tag::Compound(vec![("palette".into(), pal), ("data".into(), Tag::LongArray(pack(&vals, 4)))])),
        ]);
        let root = Tag::Compound(vec![
            ("xPos".into(), Tag::Int(33)),
            ("zPos".into(), Tag::Int(-2)),
            ("Status".into(), Tag::String("minecraft:full".into())),
            ("sections".into(), Tag::List(vec![sec])),
        ]);
        let mut nbt_bytes = Vec::new();
        write_named(&mut nbt_bytes, "", &root);
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut z, &nbt_bytes).unwrap();
        let comp = z.finish().unwrap();
        // region: header (2 sectors) + chunk at sector 2 for local (1, 30)
        let mut data = vec![0u8; 8192];
        let (lx, lz) = (1usize, 30usize);
        let i = (lx + lz * 32) * 4;
        data[i..i + 3].copy_from_slice(&[0, 0, 2]);
        data[i + 3] = 1;
        data.extend_from_slice(&((comp.len() + 1) as u32).to_be_bytes());
        data.push(2);
        data.extend_from_slice(&comp);
        data.resize(data.len().div_ceil(4096) * 4096, 0);
        let rf = RegionFile::from_bytes(PathBuf::from("r.1.-1.mca"), data);
        assert!(rf.has_chunk(1, 30));
        assert!(!rf.has_chunk(0, 0));
        let reg = Registry::new();
        let c = load_chunk(&rf, 1, 30, &reg).unwrap().unwrap();
        assert_eq!((c.cx, c.cz), (33, -2));
        let stone = c.get(5, -16, 7);
        let s = reg.get(stone);
        assert_eq!(s.name, "minecraft:stone");
        assert_eq!(s.props, vec![("a".to_string(), "2".to_string()), ("z".to_string(), "1".to_string())]);
        assert_eq!(c.get(5, -15, 7), AIR);
        assert_eq!(c.get(5, 100, 7), AIR);
    }

    // ---- tests against the real example world (skipped if not present) ----

    pub fn example_region_dir() -> Option<PathBuf> {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../exampleworld/bestes_proejct_02/dimensions/minecraft/overworld/region");
        p.is_dir().then_some(p)
    }

    #[test]
    fn real_chunk_near_spawn() {
        let Some(dir) = example_region_dir() else {
            eprintln!("example world not found, skipping");
            return;
        };
        let rf = RegionFile::open(&dir.join("r.-1.-1.mca")).unwrap();
        let reg = Registry::new();
        // Spawn (-240, 65, -144) -> chunk (-15, -9) -> local (17, 23)
        let c = load_chunk(&rf, 17, 23, &reg).unwrap().unwrap();
        assert_eq!((c.cx, c.cz), (-15, -9));
        assert!(c.is_full());
        assert_eq!(c.data_version, 4790);
        assert_eq!(c.sections.first().unwrap().0, -4);
        // The bottom layer of the overworld is all bedrock.
        for z in 0..16 {
            for x in 0..16 {
                assert_eq!(reg.get(c.get(x, -64, z)).name, "minecraft:bedrock", "at {x},{z}");
            }
        }
        // Build limit is air.
        assert_eq!(c.get(0, 319, 0), AIR);
        // Spawn chunk biomes: plains / river (palette seen in the raw NBT)
        assert_eq!(c.biomes.len(), 24);
        let names = reg.biome_names();
        let used: std::collections::BTreeSet<&str> = c.biomes.iter().flat_map(|(_, b)| b.iter()).map(|&i| names[i as usize].as_str()).collect();
        assert!(used.contains("minecraft:plains"), "{used:?}");
        // Something non-air near the surface in every column.
        for z in 0..16 {
            for x in 0..16 {
                assert!((40..120).any(|y| c.get(x, y, z) != AIR));
            }
        }
    }

    #[test]
    fn real_region_all_chunks_parse() {
        let Some(dir) = example_region_dir() else { return };
        let rf = RegionFile::open(&dir.join("r.-1.-1.mca")).unwrap();
        let reg = Registry::new();
        let mut n = 0;
        for lz in 0..32 {
            for lx in 0..32 {
                if let Some(c) = load_chunk(&rf, lx, lz, &reg).unwrap() {
                    assert_eq!(c.cx, -32 + lx as i32);
                    assert_eq!(c.cz, -32 + lz as i32);
                    n += 1;
                }
            }
        }
        assert_eq!(n, 1024);
        assert!(reg.len() > 50, "only {} states", reg.len());
    }
}
