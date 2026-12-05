//! World layout detection: level.dat version and dimension → region directory.

use crate::nbt::{self, Tag};
use anyhow::{Result, bail};
use std::path::{Path, PathBuf};

pub struct WorldInfo {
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
    Ok(WorldInfo { version_name, data_version, level_name })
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
        if let Some((x, z)) = crate::anvil::parse_region_name(&p)
            && e.metadata().map(|m| m.len() >= 8192).unwrap_or(false)
        {
            v.push((x, z, p));
        }
    }
    v.sort_by_key(|(x, z, _)| (*z, *x));
    Ok(v)
}

pub const PREFERRED_VERSIONS: &[&str] = &["26.3", "26.1.2", "26.1.1", "1.21.8", "1.21.4"];

fn launcher_version_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from);
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
    let local_appdata = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let xdg_data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    let xdg_config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);

    // ModsUndBots
    if let Some(la) = &local_appdata {
        dirs.push(la.join("ModsUndBots").join("ModsUndBots").join("data").join("shared").join("versions"));
        dirs.push(la.join("ModsUndBots").join("data").join("shared").join("versions"));
    }
    if let Some(h) = &home {
        dirs.push(h.join("Library/Application Support/ModsUndBots/data/shared/versions"));
        dirs.push(h.join(".local/share/ModsUndBots/data/shared/versions"));
    }
    if let Some(xd) = &xdg_data {
        dirs.push(xd.join("ModsUndBots/data/shared/versions"));
    }

    // Official Minecraft
    if let Some(a) = &appdata {
        dirs.push(a.join(".minecraft").join("versions"));
    }
    if let Some(h) = &home {
        dirs.push(h.join("Library/Application Support/minecraft/versions"));
        dirs.push(h.join(".minecraft/versions"));
    }

    // ModrinthApp
    if let Some(a) = &appdata {
        dirs.push(a.join("ModrinthApp").join("meta").join("versions"));
        dirs.push(a.join("com.modrinth.theseus").join("meta").join("versions"));
    }
    if let Some(la) = &local_appdata {
        dirs.push(la.join("ModrinthApp").join("meta").join("versions"));
    }
    if let Some(h) = &home {
        dirs.push(h.join("Library/Application Support/ModrinthApp/meta/versions"));
        dirs.push(h.join("Library/Application Support/com.modrinth.theseus/meta/versions"));
        dirs.push(h.join(".local/share/ModrinthApp/meta/versions"));
        dirs.push(h.join(".config/ModrinthApp/meta/versions"));
    }
    if let Some(xd) = &xdg_data {
        dirs.push(xd.join("ModrinthApp/meta/versions"));
    }
    if let Some(xc) = &xdg_config {
        dirs.push(xc.join("ModrinthApp/meta/versions"));
    }

    // PrismLauncher
    if let Some(a) = &appdata {
        dirs.push(a.join("PrismLauncher").join("meta").join("versions"));
        dirs.push(a.join("PrismLauncher").join("meta").join("net.minecraft"));
        dirs.push(a.join("PrismLauncher").join("libraries").join("com").join("mojang").join("minecraft"));
    }
    if let Some(h) = &home {
        dirs.push(h.join("Library/Application Support/PrismLauncher/meta/versions"));
        dirs.push(h.join("Library/Application Support/PrismLauncher/meta/net.minecraft"));
        dirs.push(h.join("Library/Application Support/PrismLauncher/libraries/com/mojang/minecraft"));
        dirs.push(h.join(".local/share/PrismLauncher/meta/versions"));
        dirs.push(h.join(".local/share/PrismLauncher/meta/net.minecraft"));
        dirs.push(h.join(".local/share/PrismLauncher/libraries/com/mojang/minecraft"));
    }
    if let Some(xd) = &xdg_data {
        dirs.push(xd.join("PrismLauncher/meta/versions"));
        dirs.push(xd.join("PrismLauncher/libraries/com/mojang/minecraft"));
    }

    dirs
}

fn jar_in_version_dir(base: &Path, version: &str) -> Option<PathBuf> {
    let direct = base.join(version).join(format!("{version}.jar"));
    if direct.is_file() {
        return Some(direct);
    }
    let prism_client = base.join(version).join(format!("minecraft-{version}-client.jar"));
    if prism_client.is_file() {
        return Some(prism_client);
    }
    let client = base.join(version).join("client.jar");
    if client.is_file() {
        return Some(client);
    }
    let flat = base.join(format!("{version}.jar"));
    if flat.is_file() {
        return Some(flat);
    }
    None
}

/// Discover all installed Minecraft client jars across ModsUndBots, Official, Modrinth, and PrismLauncher.
/// Returns `(version, jar_path)` pairs.
pub fn discover_client_jars() -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    let mut seen_paths = std::collections::HashSet::new();
    for base in launcher_version_dirs() {
        let Ok(entries) = std::fs::read_dir(&base) else { continue };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let Some(ver) = p.file_name().and_then(|n| n.to_str()).map(String::from) else { continue };
                if let Some(jar) = jar_in_version_dir(&base, &ver)
                    && seen_paths.insert(jar.clone())
                {
                    found.push((ver, jar));
                }
            } else if p.is_file()
                && p.extension().and_then(|e| e.to_str()) == Some("jar")
                && let Some(ver) = p.file_stem().and_then(|n| n.to_str()).map(String::from)
                && seen_paths.insert(p.clone())
            {
                found.push((ver, p));
            }
        }
    }
    found
}

/// Default client jar locations for a version name, with fallback to preferred versions.
pub fn find_client_jar(version: &str) -> Option<PathBuf> {
    let dirs = launcher_version_dirs();
    if !version.is_empty()
        && let Some(p) = dirs.iter().find_map(|b| jar_in_version_dir(b, version))
    {
        return Some(p);
    }
    for pref in PREFERRED_VERSIONS {
        if *pref == version {
            continue;
        }
        if let Some(p) = dirs.iter().find_map(|b| jar_in_version_dir(b, pref)) {
            return Some(p);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_dimensions_and_layouts() {
        assert_eq!(parse_dimension("overworld"), ("minecraft".into(), "overworld".into()));
        assert_eq!(parse_dimension("nether"), ("minecraft".into(), "the_nether".into()));
        assert_eq!(parse_dimension("end"), ("minecraft".into(), "the_end".into()));
        assert_eq!(parse_dimension("mymod:custom"), ("mymod".into(), "custom".into()));

        let root = std::env::temp_dir().join(format!("duerer_world_layout_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("dimensions/minecraft/overworld/region")).unwrap();
        std::fs::create_dir_all(root.join("DIM-1/region")).unwrap();
        assert_eq!(region_dir(&root, "overworld").unwrap(), root.join("dimensions/minecraft/overworld/region"));
        assert_eq!(region_dir(&root, "the_nether").unwrap(), root.join("DIM-1/region"));
        let dims = list_dimensions(&root);
        assert_eq!(dims, vec!["minecraft:overworld".to_string(), "minecraft:the_nether".to_string()]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
