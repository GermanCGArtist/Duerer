//! World layout detection: level.dat version and dimension → region directory.

use crate::nbt::{self, Tag};
use anyhow::{bail, Result};
use std::path::{Path, PathBuf};

pub struct WorldInfo {
    pub root: PathBuf,
    pub version_name: Option<String>,
    pub data_version: Option<i32>,
    pub level_name: Option<String>,
}

pub fn read_world_info(root: &Path) -> Result<WorldInfo> {
    let ld = root.join("level.dat");
    if !ld.is_file() {
        bail!("{} has no level.dat – not a Minecraft world folder", root.display());
    }
    let t = nbt::parse_gzip_file(&ld)?;
    let data = t.get("Data");
    let version_name = data.and_then(|d| d.get("Version")).and_then(|v| v.get("Name")).and_then(Tag::as_str).map(String::from);
    let data_version = data.and_then(|d| d.get("DataVersion")).and_then(Tag::as_i32);
    let level_name = data.and_then(|d| d.get("LevelName")).and_then(Tag::as_str).map(String::from);
    Ok(WorldInfo { root: root.to_path_buf(), version_name, data_version, level_name })
}

/// Normalise "overworld", "nether", "minecraft:the_end", "mymod:foo" into (namespace, id).
pub fn parse_dimension(s: &str) -> (String, String) {
    let (ns, id) = s.split_once(':').unwrap_or(("minecraft", s));
    let id = match id {
        "nether" => "the_nether",
        "end" => "the_end",
        o => o,
    };
    (ns.to_string(), id.to_string())
}

/// Find the region folder for a dimension. Supports the new
/// `dimensions/<ns>/<id>/region` layout (26.x) and the classic one.
pub fn region_dir(root: &Path, dim: &str) -> Result<PathBuf> {
    let (ns, id) = parse_dimension(dim);
    let new = root.join("dimensions").join(&ns).join(&id).join("region");
    if new.is_dir() {
        return Ok(new);
    }
    let classic = match (ns.as_str(), id.as_str()) {
        ("minecraft", "overworld") => root.join("region"),
        ("minecraft", "the_nether") => root.join("DIM-1").join("region"),
        ("minecraft", "the_end") => root.join("DIM1").join("region"),
        _ => root.join("dimensions").join(&ns).join(&id).join("region"),
    };
    if classic.is_dir() {
        return Ok(classic);
    }
    bail!("no region folder for dimension {ns}:{id} (tried {} and {})", new.display(), classic.display())
}

/// List dimensions available in the world (new layout + classic).
pub fn list_dimensions(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(nss) = std::fs::read_dir(root.join("dimensions")) {
        for ns in nss.flatten() {
            if let Ok(ids) = std::fs::read_dir(ns.path()) {
                for id in ids.flatten() {
                    if id.path().join("region").is_dir() {
                        out.push(format!("{}:{}", ns.file_name().to_string_lossy(), id.file_name().to_string_lossy()));
                    }
                }
            }
        }
    }
    for (d, n) in [("region", "minecraft:overworld"), ("DIM-1/region", "minecraft:the_nether"), ("DIM1/region", "minecraft:the_end")] {
        if root.join(d).is_dir() && !out.iter().any(|o| o == n) {
            out.push(n.to_string());
        }
    }
    out.sort();
    out
}

/// All region files in a folder as (rx, rz, path).
pub fn list_regions(dir: &Path) -> Result<Vec<(i32, i32, PathBuf)>> {
    let mut v = Vec::new();
    for e in std::fs::read_dir(dir)?.flatten() {
        let p = e.path();
        if let Some((x, z)) = crate::anvil::parse_region_name(&p) {
            if e.metadata().map(|m| m.len() >= 8192).unwrap_or(false) {
                v.push((x, z, p));
            }
        }
    }
    v.sort_by_key(|(x, z, _)| (*z, *x));
    Ok(v)
}

/// Default client jar locations for a version name.
pub fn find_client_jar(version: &str) -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut bases = Vec::new();
    if let Some(h) = &home {
        bases.push(h.join("Library/Application Support/minecraft"));
        bases.push(h.join(".minecraft"));
    }
    if let Some(a) = std::env::var_os("APPDATA") {
        bases.push(PathBuf::from(a).join(".minecraft"));
    }
    bases.into_iter().map(|b| b.join("versions").join(version).join(format!("{version}.jar"))).find(|p| p.is_file())
}
