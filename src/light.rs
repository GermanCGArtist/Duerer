//! Light-emitting blocks: vanilla light levels and how their textures emit.
//!
//! The game lights the world with a block-light grid; a path tracer needs emitting surfaces
//! instead. Each light block gets emissive materials whose strength scales with its light level.
//! Only the glowing part of a texture emits (brightness mask), except for full-bright blocks.
//!
//! TODO(lights): optional UsdLux sphere lights for small sources (faster convergence, other
//!   renderers), and a light-level -> radiance calibration against in-game screenshots.

use crate::registry::BlockState;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EmitMode {
    /// Every visible pixel emits (glowstone, sea lantern, froglights, lit redstone lamp, lava).
    Full,
    /// Only bright pixels emit (torch flame, lantern window, jack o'lantern face, ...).
    Masked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Emit {
    pub mode: EmitMode,
    pub level: u8,
}

fn lit(s: &BlockState) -> bool {
    s.prop("lit") == Some("true")
}

fn int(s: &BlockState, k: &str) -> u8 {
    s.prop(k).and_then(|v| v.parse().ok()).unwrap_or(0)
}

/// Vanilla light level of a block state (0 = no light).
pub fn light_level(s: &BlockState) -> u8 {
    let n = s.short_name();
    match n {
        "glowstone" | "sea_lantern" | "shroomlight" | "jack_o_lantern" | "lantern" | "beacon" | "end_gateway" | "lava" | "fire" | "conduit" => 15,
        "ochre_froglight" | "verdant_froglight" | "pearlescent_froglight" => 15,
        "redstone_lamp" => {
            if lit(s) {
                15
            } else {
                0
            }
        }
        "campfire" => {
            if lit(s) {
                15
            } else {
                0
            }
        }
        "soul_campfire" => {
            if lit(s) {
                10
            } else {
                0
            }
        }
        "torch" | "wall_torch" | "end_rod" => 14,
        "copper_torch" | "copper_wall_torch" => 14,
        "cave_vines" | "cave_vines_plant" => {
            if s.prop("berries") == Some("true") {
                14
            } else {
                0
            }
        }
        "furnace" | "blast_furnace" | "smoker" => {
            if lit(s) {
                13
            } else {
                0
            }
        }
        "nether_portal" => 11,
        "soul_torch" | "soul_wall_torch" | "soul_lantern" | "soul_fire" | "crying_obsidian" => 10,
        "redstone_ore" | "deepslate_redstone_ore" => {
            if lit(s) {
                9
            } else {
                0
            }
        }
        "redstone_torch" | "redstone_wall_torch" => {
            if lit(s) {
                7
            } else {
                0
            }
        }
        "enchanting_table" | "glow_lichen" | "ender_chest" => 7,
        "amethyst_cluster" => 5,
        "large_amethyst_bud" => 4,
        "magma_block" => 3,
        "medium_amethyst_bud" => 2,
        "small_amethyst_bud" | "brewing_stand" | "brown_mushroom" | "dragon_egg" | "end_portal_frame" | "sculk_sensor" | "calibrated_sculk_sensor" => 1,
        "respawn_anchor" => [0, 3, 7, 11, 15][int(s, "charges").min(4) as usize],
        "sea_pickle" => {
            if s.prop("waterlogged") == Some("true") {
                3 + 3 * int(s, "pickles").clamp(1, 4)
            } else {
                0
            }
        }
        n if n == "candle" || n.ends_with("_candle") => {
            if lit(s) {
                3 * int(s, "candles").clamp(1, 4)
            } else {
                0
            }
        }
        n if n.ends_with("copper_bulb") => {
            if !lit(s) {
                0
            } else if n.contains("oxidized") {
                4
            } else if n.contains("weathered") {
                8
            } else if n.contains("exposed") {
                12
            } else {
                15
            }
        }
        _ => 0,
    }
}

pub fn emit_mode(s: &BlockState) -> EmitMode {
    match s.short_name() {
        "glowstone"
        | "sea_lantern"
        | "shroomlight"
        | "redstone_lamp"
        | "lava"
        | "fire"
        | "soul_fire"
        | "end_rod"
        | "ochre_froglight"
        | "verdant_froglight"
        | "pearlescent_froglight"
        | "nether_portal" => EmitMode::Full,
        n if n.ends_with("copper_bulb") => EmitMode::Masked,
        _ => EmitMode::Masked,
    }
}

/// Texture names that mark "the glowing part" of a block. If a light block uses any texture
/// matching these, only those textures emit (jack o'lantern face, furnace front, campfire fire).
pub fn is_glow_texture(tex: &str) -> bool {
    let name = tex.rsplit('/').next().unwrap_or(tex);
    name.ends_with("_on") || name.contains("_on_") || name.contains("_lit") || name.contains("_fire") || name.starts_with("fire") || name.contains("jack_o_lantern")
}

#[cfg(test)]
mod tests {
    use super::*;
    fn st(n: &str, p: &[(&str, &str)]) -> BlockState {
        BlockState { name: format!("minecraft:{n}"), props: p.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect() }
    }
    #[test]
    fn levels() {
        assert_eq!(light_level(&st("glowstone", &[])), 15);
        assert_eq!(light_level(&st("torch", &[])), 14);
        assert_eq!(light_level(&st("wall_torch", &[("facing", "north")])), 14);
        assert_eq!(light_level(&st("soul_lantern", &[])), 10);
        assert_eq!(light_level(&st("furnace", &[("lit", "false")])), 0);
        assert_eq!(light_level(&st("furnace", &[("lit", "true")])), 13);
        assert_eq!(light_level(&st("redstone_lamp", &[("lit", "true")])), 15);
        assert_eq!(light_level(&st("white_candle", &[("candles", "3"), ("lit", "true")])), 9);
        assert_eq!(light_level(&st("sea_pickle", &[("pickles", "4"), ("waterlogged", "true")])), 15);
        assert_eq!(light_level(&st("weathered_copper_bulb", &[("lit", "true")])), 8);
        assert_eq!(light_level(&st("stone", &[])), 0);
        assert!(is_glow_texture("minecraft:block/furnace_front_on"));
        assert!(is_glow_texture("minecraft:block/campfire_log_lit"));
        assert!(!is_glow_texture("minecraft:block/pumpkin_side"));
        assert!(!is_glow_texture("minecraft:block/campfire_log"), "campfire contains 'fire'");
        assert!(is_glow_texture("minecraft:block/campfire_fire"));
        assert!(is_glow_texture("minecraft:block/fire_0"));
    }
}
