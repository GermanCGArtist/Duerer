//! Geometry that depends on block-entity NBT (not on the block state): sign text and banner
//! flags with their patterns. Generated per block entity while meshing; materials are created
//! in a pre-pass (see export.rs).
//!
//! TODO(block-entities): hanging-sign text, player head skins (profile -> skin download is out of
//!   scope offline), lectern/enchanting books, decorated pot sherds.

use crate::entity::{banner_flag_part, part_quads, Pose};
use crate::font::{component_text, Font};
use crate::nbt::Tag;
use crate::registry::BlockState;
use crate::textures::{Layer, MatKind};

pub type QuadUv = ([[f32; 3]; 4], [[f32; 2]; 4]);

pub struct Extra {
    pub layers: Vec<Layer>,
    pub kind: Option<MatKind>,
    pub quads: Vec<QuadUv>,
}

/// DyeColor.getTextColor()
fn text_color(dye: &str) -> u32 {
    match dye {
        "white" => 0xFFFFFF,
        "orange" => 0xFF681F,
        "magenta" => 0xFF00FF,
        "light_blue" => 0x9AC0CD,
        "yellow" => 0xFFFF00,
        "lime" => 0xBFFF00,
        "pink" => 0xFF69B4,
        "gray" => 0x808080,
        "light_gray" => 0xD3D3D3,
        "cyan" => 0x00FFFF,
        "purple" => 0xA020F0,
        "blue" => 0x0000FF,
        "brown" => 0x8B4513,
        "green" => 0x00FF00,
        "red" => 0xFF0000,
        _ => 0x000000,
    }
}

/// DyeColor.getTextureDiffuseColor() (banner tints)
pub fn dye_color(dye: &str) -> Option<u32> {
    Some(match dye {
        "white" => 0xF9FFFE,
        "orange" => 0xF9801D,
        "magenta" => 0xC74EBD,
        "light_blue" => 0x3AB3DA,
        "yellow" => 0xFED83D,
        "lime" => 0x80C71F,
        "pink" => 0xF38BAA,
        "gray" => 0x474F52,
        "light_gray" => 0x9D9D97,
        "cyan" => 0x169C9C,
        "purple" => 0x8932B8,
        "blue" => 0x3C44AA,
        "brown" => 0x835432,
        "green" => 0x5E7C16,
        "red" => 0xB02E26,
        "black" => 0x1D1D21,
        _ => return None,
    })
}

/// Colour the game draws sign text with (SignRenderer.getDarkColor / glowing variant).
pub fn sign_text_rgb(dye: &str, glowing: bool) -> [u8; 3] {
    let c = text_color(dye);
    if glowing {
        return crate::biome::rgb(if c == 0 { 0xF0EBCC } else { c });
    }
    let d = |v: u32| ((v & 0xFF) as f64 * 0.4) as u8;
    [d(c >> 16), d(c >> 8), d(c)]
}

const WOODS: &[&str] = &["dark_oak", "pale_oak", "oak", "spruce", "birch", "jungle", "acacia", "mangrove", "cherry", "bamboo", "crimson", "warped"];

pub struct Stats {
    pub glyphs: usize,
    pub missing: usize,
}

/// All extras for one block entity.
pub fn extras(s: &BlockState, tag: &Tag, font: Option<&Font>, stats: &mut Stats) -> Vec<Extra> {
    let n = s.short_name();
    let mut out = Vec::new();
    // ---- sign text ----
    let wood = n.strip_suffix("_wall_sign").or_else(|| n.strip_suffix("_sign")).filter(|w| WOODS.contains(w));
    if let (Some(_), Some(font)) = (wood, font) {
        let wall = n.ends_with("_wall_sign");
        let rot = if wall {
            match s.prop("facing").unwrap_or("south") {
                "west" => 90.0,
                "north" => 180.0,
                "east" => 270.0,
                _ => 0.0,
            }
        } else {
            s.prop("rotation").and_then(|r| r.parse::<f32>().ok()).unwrap_or(0.0) * 22.5
        };
        let k = 2.0 / 3.0;
        for (side, key) in [(0.0, "front_text"), (180.0, "back_text")] {
            if wall && side != 0.0 {
                continue; // the back of a wall sign faces the wall
            }
            let Some(t) = tag.get(key) else { continue };
            let lines: Vec<String> = t.get("messages").and_then(Tag::as_list).into_iter().flatten().map(component_text).collect();
            if lines.iter().all(|l| l.trim().is_empty()) {
                continue;
            }
            let dye = t.get("color").and_then(Tag::as_str).unwrap_or("black");
            let glowing = t.get("has_glowing_text").and_then(Tag::as_i64).unwrap_or(0) != 0;
            let rgb = sign_text_rgb(dye, glowing);
            // SignRenderer: translateSign, (back: rotate 180), translateSignText, scale(f, -f, f)
            let mut pose = Pose::id().tr(0.5, 0.75 * k, 0.5).ry(-rot);
            if wall {
                pose = pose.tr(0.0, -0.3125, -0.4375);
            }
            let f = 0.015625 * k;
            let pose = pose.ry(side).tr(0.0, 0.33333334, 0.046666667).sc(f, -f, f);
            let front = pose.apply([0.0, 0.0, 1.0]);
            let origin = pose.apply([0.0; 3]);
            let facing = [front[0] - origin[0], front[1] - origin[1], front[2] - origin[2]];
            let mut by_tex: Vec<Extra> = Vec::new();
            for (i, line) in lines.iter().enumerate().take(4) {
                let mut x = -font.width(line) / 2.0;
                let y = i as f32 * 10.0 - 20.0;
                for c in line.chars() {
                    let Some(adv) = font.advance(c) else {
                        stats.missing += 1;
                        continue;
                    };
                    if let Some(g) = font.glyph(c) {
                        let [u0, v0, cw, ch] = g.cell;
                        let (x0, x1) = (x, x + cw * g.scale);
                        let (y0, y1) = (y + g.top, y + g.top + ch * g.scale);
                        // TL, BL, BR, TR in font space (y down)
                        let pos = [[x0, y0, 0.0], [x0, y1, 0.0], [x1, y1, 0.0], [x1, y0, 0.0]].map(|p| pose.apply(p));
                        let [tw, th] = g.tex_size;
                        let st = [[u0, v0], [u0, v0 + ch], [u0 + cw, v0 + ch], [u0 + cw, v0]].map(|[u, v]| [u / tw, 1.0 - v / th]);
                        // the text faces the sign's front; fix the winding the y-flip mirrored
                        let e1 = [pos[1][0] - pos[0][0], pos[1][1] - pos[0][1], pos[1][2] - pos[0][2]];
                        let e2 = [pos[3][0] - pos[0][0], pos[3][1] - pos[0][1], pos[3][2] - pos[0][2]];
                        let nrm = [e1[1] * e2[2] - e1[2] * e2[1], e1[2] * e2[0] - e1[0] * e2[2], e1[0] * e2[1] - e1[1] * e2[0]];
                        let q = if nrm[0] * facing[0] + nrm[1] * facing[1] + nrm[2] * facing[2] < 0.0 {
                            ([pos[0], pos[3], pos[2], pos[1]], [st[0], st[3], st[2], st[1]])
                        } else {
                            (pos, st)
                        };
                        let layers = vec![Layer { tex: g.tex.clone(), tint: Some(rgb) }];
                        match by_tex.iter_mut().find(|e| e.layers == layers) {
                            Some(e) => e.quads.push(q),
                            None => by_tex.push(Extra { layers, kind: glowing.then_some(MatKind::Glow), quads: vec![q] }),
                        }
                        stats.glyphs += 1;
                    }
                    x += adv;
                }
            }
            out.extend(by_tex);
        }
    }
    // ---- banner flag with patterns ----
    if n.ends_with("_banner") {
        let base = crate::entity::color_prefix(n).map(|(_, c)| c).unwrap_or(0xF9FFFE);
        let mut layers = vec![
            Layer { tex: "minecraft:entity/banner/banner_base".into(), tint: None },
            Layer { tex: "minecraft:entity/banner/base".into(), tint: Some(crate::biome::rgb(base)) },
        ];
        for p in tag.get("patterns").and_then(Tag::as_list).into_iter().flatten() {
            let id = match p.get("pattern") {
                Some(Tag::String(s)) => s.clone(),
                Some(c @ Tag::Compound(_)) => c.get("asset_id").and_then(Tag::as_str).unwrap_or("").to_string(),
                _ => continue,
            };
            let Some(col) = p.get("color").and_then(Tag::as_str).and_then(dye_color) else { continue };
            let (ns, path) = crate::assets::split_id(&id);
            if path.is_empty() {
                continue;
            }
            layers.push(Layer { tex: format!("{ns}:entity/banner/{path}"), tint: Some(crate::biome::rgb(col)) });
        }
        if let Some(part) = banner_flag_part(s) {
            out.push(Extra { layers, kind: None, quads: part_quads(&part) });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(n: &str, p: &[(&str, &str)]) -> BlockState {
        BlockState { name: format!("minecraft:{n}"), props: p.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect() }
    }
    fn sign_tag(lines: &[&str], color: &str, glow: bool) -> Tag {
        let msgs = Tag::List(lines.iter().map(|l| Tag::String(l.to_string())).collect());
        Tag::Compound(vec![(
            "front_text".into(),
            Tag::Compound(vec![("messages".into(), msgs), ("color".into(), Tag::String(color.into())), ("has_glowing_text".into(), Tag::Byte(glow as i8))]),
        )])
    }

    #[test]
    fn text_colors() {
        assert_eq!(sign_text_rgb("black", false), [0, 0, 0]);
        assert_eq!(sign_text_rgb("black", true), [0xF0, 0xEB, 0xCC]);
        assert_eq!(sign_text_rgb("red", false), [102, 0, 0]);
        assert_eq!(sign_text_rgb("red", true), [255, 0, 0]);
    }

    #[test]
    fn sign_text_on_the_board() {
        let Some(j) = crate::world::find_client_jar("26.1.2") else { return };
        let mut a = crate::assets::Assets::empty();
        a.push(&j).unwrap();
        let font = Font::load(&a, "minecraft:default");
        let mut stats = Stats { glyphs: 0, missing: 0 };
        // Standing sign facing south: text in front of the board (z > 0.5417), centred on x = 0.5.
        let ex = extras(&st("oak_sign", &[("rotation", "0")]), &sign_tag(&["Hello", "", "", ""], "black", false), Some(&font), &mut stats);
        assert_eq!(stats.glyphs, 5);
        let pts: Vec<[f32; 3]> = ex.iter().flat_map(|e| e.quads.iter().flat_map(|q| q.0)).collect();
        let (minx, maxx) = (pts.iter().map(|p| p[0]).fold(9.0, f32::min), pts.iter().map(|p| p[0]).fold(-9.0, f32::max));
        assert!(((minx + maxx) / 2.0 - 0.5).abs() < 0.02, "centred: {minx} {maxx}");
        assert!(pts.iter().all(|p| (p[2] - 0.5467).abs() < 1e-3), "text plane just in front of the board");
        // first line sits in the upper part of the board (board 9.33..17.33 px)
        let maxy = pts.iter().map(|p| p[1]).fold(-9.0, f32::max);
        assert!(maxy < 17.33 / 16.0 && maxy > 0.95, "{maxy}");
        // quads face south (+z)
        for e in &ex {
            for (p, _) in &e.quads {
                let e1 = [p[1][0] - p[0][0], p[1][1] - p[0][1], p[1][2] - p[0][2]];
                let e2 = [p[3][0] - p[0][0], p[3][1] - p[0][1], p[3][2] - p[0][2]];
                assert!(e1[0] * e2[1] - e1[1] * e2[0] > 0.0, "normal must point +z");
            }
        }
        // wall sign facing north: text near the south wall, facing north
        let ex = extras(&st("oak_wall_sign", &[("facing", "north")]), &sign_tag(&["Hi", "", "", ""], "black", true), Some(&font), &mut stats);
        assert_eq!(ex[0].kind, Some(MatKind::Glow));
        assert!(ex[0].quads.iter().all(|q| q.0.iter().all(|p| p[2] > 0.85)), "on the south side");
        // umlaut renders
        let before = stats.missing;
        extras(&st("oak_sign", &[("rotation", "0")]), &sign_tag(&["drück F3+T", "", "", ""], "black", false), Some(&font), &mut stats);
        assert_eq!(stats.missing, before);
    }

    #[test]
    fn banner_layers_from_patterns() {
        let pats = Tag::List(vec![Tag::Compound(vec![("pattern".into(), Tag::String("minecraft:rhombus".into())), ("color".into(), Tag::String("cyan".into()))])]);
        let tag = Tag::Compound(vec![("patterns".into(), pats)]);
        let mut stats = Stats { glyphs: 0, missing: 0 };
        let ex = extras(&st("white_banner", &[("rotation", "0")]), &tag, None, &mut stats);
        assert_eq!(ex.len(), 1);
        assert_eq!(ex[0].layers.len(), 3);
        assert_eq!(ex[0].layers[2].tex, "minecraft:entity/banner/rhombus");
        assert_eq!(ex[0].layers[2].tint, Some(crate::biome::rgb(0x169C9C)));
        assert_eq!(ex[0].quads.len(), 6);
    }

    #[test]
    fn long_layer_stacks_get_short_names() {
        let dir = std::env::temp_dir().join(format!("duerer_names_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("textures")).unwrap();
        let mut m = crate::textures::Materials::new(dir.clone(), 1);
        let layers: Vec<Layer> = (0..12).map(|i| Layer { tex: format!("minecraft:entity/banner/pattern_number_{i}"), tint: Some([i as u8, 0, 0]) }).collect();
        let a = crate::assets::Assets::empty();
        let id = m.get(&a, &layers, None).unwrap();
        assert!(m.list[id as usize].name.len() <= 64, "{}", m.list[id as usize].name);
        let _ = std::fs::remove_dir_all(dir);
    }
}
