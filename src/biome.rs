//! Biome tints: which blocks are tinted how, and the per-biome colours computed the way
//! the game does (worldgen biome JSON + colormaps from the client jar).
//!
//! TODO(swamp-noise): swamp grass alternates between two colours via a noise function;
//!   v0.1.4 always uses the warmer one (#6A7039).

use crate::assets::{Assets, split_id};
use crate::registry::BlockState;
use image::RgbaImage;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TintKind {
    Grass = 0,
    Foliage = 1,
    DryFoliage = 2,
    Water = 3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tint {
    Biome(TintKind),
    Fixed([u8; 3]),
}

pub fn rgb(c: u32) -> [u8; 3] {
    [(c >> 16) as u8, (c >> 8) as u8, c as u8]
}

/// Colour used when biome tinting is off or the biome is unknown (plains).
pub fn default_color(k: TintKind) -> [u8; 3] {
    match k {
        TintKind::Grass => rgb(0x91BD59),
        TintKind::Foliage => rgb(0x77AB2F),
        TintKind::DryFoliage => rgb(0xA0794D),
        TintKind::Water => rgb(0x3F76E4),
    }
}

/// How a block's `tintindex` faces are coloured.
pub fn tint_of(s: &BlockState) -> Tint {
    let n = s.short_name();
    let prop_i = |k: &str| s.prop(k).and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
    match n {
        "birch_leaves" => Tint::Fixed(rgb(0x80A755)),
        "spruce_leaves" => Tint::Fixed(rgb(0x619961)),
        "lily_pad" => Tint::Fixed(rgb(0x208030)),
        "redstone_wire" => {
            // RedStoneWireBlock colour ramp by power 0..15
            let f = prop_i("power") as f32 / 15.0;
            let r = f * 0.6 + if f > 0.0 { 0.4 } else { 0.3 };
            let g = (f * f * 0.7 - 0.5).clamp(0.0, 1.0);
            let b = (f * f * 0.6 - 0.7).clamp(0.0, 1.0);
            Tint::Fixed([(r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8])
        }
        "pumpkin_stem" | "melon_stem" => {
            let a = prop_i("age");
            Tint::Fixed([(a * 32) as u8, (255 - a * 8) as u8, (a * 4) as u8])
        }
        "attached_pumpkin_stem" | "attached_melon_stem" => Tint::Fixed([224, 199, 28]),
        "leaf_litter" => Tint::Biome(TintKind::DryFoliage),
        "water" | "bubble_column" => Tint::Biome(TintKind::Water),
        n if n.ends_with("leaves") || n == "vine" => Tint::Biome(TintKind::Foliage),
        _ => Tint::Biome(TintKind::Grass),
    }
}

fn parse_color(v: Option<&Value>) -> Option<u32> {
    match v? {
        Value::String(s) => u32::from_str_radix(s.trim_start_matches('#'), 16).ok(),
        Value::Number(n) => n.as_u64().map(|x| x as u32),
        _ => None,
    }
}

pub struct ColorMaps {
    grass: Option<RgbaImage>,
    foliage: Option<RgbaImage>,
    dry: Option<RgbaImage>,
}

impl ColorMaps {
    pub fn load(a: &Assets) -> Self {
        let l = |n: &str| a.read(&format!("assets/minecraft/textures/colormap/{n}.png")).and_then(|b| image::load_from_memory(&b).ok()).map(|i| i.to_rgba8());
        ColorMaps { grass: l("grass"), foliage: l("foliage"), dry: l("dry_foliage") }
    }
}

/// The game's colormap lookup (BiomeColors / GrassColor.get).
fn colormap(map: &Option<RgbaImage>, temp: f32, downfall: f32) -> Option<[u8; 3]> {
    let m = map.as_ref()?;
    let t = temp.clamp(0.0, 1.0);
    let d = downfall.clamp(0.0, 1.0) * t;
    let x = ((1.0 - t) * 255.0) as u32;
    let y = ((1.0 - d) * 255.0) as u32;
    if x >= m.width() || y >= m.height() {
        return None;
    }
    let p = m.get_pixel(x, y);
    Some([p[0], p[1], p[2]])
}

/// [grass, foliage, dry_foliage, water] for one biome id like "minecraft:plains".
pub fn biome_colors(a: &Assets, maps: &ColorMaps, id: &str) -> [[u8; 3]; 4] {
    let defaults = [TintKind::Grass, TintKind::Foliage, TintKind::DryFoliage, TintKind::Water].map(default_color);
    if id.is_empty() {
        return defaults;
    }
    let (ns, p) = split_id(id);
    let Some(j) = a.read_json(&format!("data/{ns}/worldgen/biome/{p}.json")) else { return defaults };
    let temp = j.get("temperature").and_then(Value::as_f64).unwrap_or(0.8) as f32;
    let down = j.get("downfall").and_then(Value::as_f64).unwrap_or(0.4) as f32;
    let fx = j.get("effects");
    let e = |k: &str| parse_color(fx.and_then(|f| f.get(k)));
    let mut grass = e("grass_color").map(rgb).or_else(|| colormap(&maps.grass, temp, down)).unwrap_or(defaults[0]);
    match fx.and_then(|f| f.get("grass_color_modifier")).and_then(Value::as_str) {
        Some("swamp") => grass = rgb(0x6A7039),
        Some("dark_forest") => {
            let c = ((grass[0] as u32) << 16) | ((grass[1] as u32) << 8) | grass[2] as u32;
            grass = rgb(((c & 0xFEFEFE) + 0x28340A) >> 1);
        }
        _ => {}
    }
    let foliage = e("foliage_color").map(rgb).or_else(|| colormap(&maps.foliage, temp, down)).unwrap_or(defaults[1]);
    let dry = e("dry_foliage_color").map(rgb).or_else(|| colormap(&maps.dry, temp, down)).unwrap_or(defaults[2]);
    let water = e("water_color").map(rgb).unwrap_or(defaults[3]);
    [grass, foliage, dry, water]
}

pub fn quantize(c: [f32; 3], step: u8) -> [u8; 3] {
    let s = step.max(1) as f32;
    c.map(|v| ((v / s).round() * s).clamp(0.0, 255.0) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tint_classes() {
        let st = |n: &str, p: &[(&str, &str)]| BlockState { name: format!("minecraft:{n}"), props: p.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect() };
        assert_eq!(tint_of(&st("grass_block", &[])), Tint::Biome(TintKind::Grass));
        assert_eq!(tint_of(&st("oak_leaves", &[])), Tint::Biome(TintKind::Foliage));
        assert_eq!(tint_of(&st("vine", &[])), Tint::Biome(TintKind::Foliage));
        assert_eq!(tint_of(&st("birch_leaves", &[])), Tint::Fixed(rgb(0x80A755)));
        assert_eq!(tint_of(&st("water", &[])), Tint::Biome(TintKind::Water));
        assert_eq!(tint_of(&st("redstone_wire", &[("power", "0")])), Tint::Fixed([76, 0, 0]));
        assert_eq!(tint_of(&st("redstone_wire", &[("power", "15")])), Tint::Fixed([255, 50, 0]));
    }

    #[test]
    fn real_biomes() {
        let Some(j) = crate::world::find_client_jar("26.1.2") else { return };
        let mut a = Assets::empty();
        a.push(&j).unwrap();
        let maps = ColorMaps::load(&a);
        let plains = biome_colors(&a, &maps, "minecraft:plains");
        assert_eq!(plains[0], rgb(0x91BD59), "plains grass from colormap");
        assert_eq!(plains[1], rgb(0x77AB2F), "plains foliage from colormap");
        assert_eq!(plains[3], rgb(0x3F76E4));
        let badlands = biome_colors(&a, &maps, "minecraft:badlands");
        assert_eq!(badlands[0], rgb(0x90814D), "explicit grass_color");
        let swamp = biome_colors(&a, &maps, "minecraft:swamp");
        assert_eq!(swamp[0], rgb(0x6A7039));
        assert_eq!(swamp[3], rgb(0x617B64));
        let unknown = biome_colors(&a, &maps, "mymod:nowhere");
        assert_eq!(unknown, [TintKind::Grass, TintKind::Foliage, TintKind::DryFoliage, TintKind::Water].map(default_color));
    }
}
