//! Minecraft bitmap font (assets/<ns>/font/*.json): `reference`, `bitmap` and `space` providers.
//! Glyph metrics follow the game's BitmapProvider: cell size = image / grid, scale = height / cell
//! height, advance = round(used pixel width * scale) + 1.
//!
//! TODO(unifont): characters only covered by the `unihex` provider (CJK etc.) are skipped
//!   and counted as missing.

use crate::assets::{Assets, split_id};
use serde_json::Value;
use std::collections::HashMap;

#[derive(Clone, Debug)]
pub struct Glyph {
    /// Texture id for the material system, e.g. "minecraft:font/ascii".
    pub tex: String,
    pub tex_size: [f32; 2],
    /// Cell origin and size in texture pixels.
    pub cell: [f32; 4],
    /// Font units per texture pixel.
    pub scale: f32,
    /// Vertical offset of the cell top relative to the line top (font units).
    pub top: f32,
    pub advance: f32,
}

#[derive(Default)]
pub struct Font {
    glyphs: HashMap<char, Glyph>,
    spaces: HashMap<char, f32>,
}

impl Font {
    pub fn load(a: &Assets, id: &str) -> Font {
        let mut f = Font::default();
        f.load_into(a, id, 0);
        f
    }

    fn load_into(&mut self, a: &Assets, id: &str, depth: u32) {
        if depth > 8 {
            return;
        }
        let (ns, p) = split_id(id);
        let Some(j) = a.read_json(&format!("assets/{ns}/font/{p}.json")) else { return };
        for prov in j.get("providers").and_then(Value::as_array).into_iter().flatten() {
            match prov.get("type").and_then(Value::as_str) {
                Some("reference") => {
                    if let Some(r) = prov.get("id").and_then(Value::as_str) {
                        self.load_into(a, r, depth + 1);
                    }
                }
                Some("space") => {
                    for (k, v) in prov.get("advances").and_then(Value::as_object).into_iter().flatten() {
                        if let (Some(c), Some(adv)) = (k.chars().next(), v.as_f64()) {
                            self.spaces.entry(c).or_insert(adv as f32);
                        }
                    }
                }
                Some("bitmap") => self.load_bitmap(a, prov),
                _ => {} // unihex / ttf: not supported
            }
        }
    }

    fn load_bitmap(&mut self, a: &Assets, prov: &Value) {
        let Some(file) = prov.get("file").and_then(Value::as_str) else { return };
        let (ns, p) = split_id(file);
        let Some(img) = a.read(&format!("assets/{ns}/textures/{p}")).and_then(|b| image::load_from_memory(&b).ok()).map(|i| i.to_rgba8()) else { return };
        let rows: Vec<Vec<char>> = prov.get("chars").and_then(Value::as_array).into_iter().flatten().filter_map(|r| r.as_str()).map(|r| r.chars().collect()).collect();
        let cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
        if rows.is_empty() || cols == 0 {
            return;
        }
        let (cw, ch) = (img.width() / cols as u32, img.height() / rows.len() as u32);
        if cw == 0 || ch == 0 {
            return;
        }
        let height = prov.get("height").and_then(Value::as_f64).unwrap_or(8.0) as f32;
        let ascent = prov.get("ascent").and_then(Value::as_f64).unwrap_or(7.0) as f32;
        let scale = height / ch as f32;
        let tex = format!("{ns}:{}", p.strip_suffix(".png").unwrap_or(p));
        for (ry, row) in rows.iter().enumerate() {
            for (rx, &c) in row.iter().enumerate() {
                if c == '\0' || self.glyphs.contains_key(&c) {
                    continue;
                }
                let (x0, y0) = (rx as u32 * cw, ry as u32 * ch);
                // used width: rightmost column with any visible pixel
                let used = (0..cw).rev().find(|&x| (0..ch).any(|y| img.get_pixel(x0 + x, y0 + y)[3] > 0)).map(|x| x + 1).unwrap_or(0);
                self.glyphs.insert(
                    c,
                    Glyph {
                        tex: tex.clone(),
                        tex_size: [img.width() as f32, img.height() as f32],
                        cell: [x0 as f32, y0 as f32, cw as f32, ch as f32],
                        scale,
                        top: 7.0 - ascent,
                        advance: (used as f32 * scale + 0.5).floor() + 1.0,
                    },
                );
            }
        }
    }

    pub fn glyph(&self, c: char) -> Option<&Glyph> {
        self.glyphs.get(&c)
    }

    pub fn advance(&self, c: char) -> Option<f32> {
        self.spaces.get(&c).copied().or_else(|| self.glyphs.get(&c).map(|g| g.advance))
    }

    pub fn width(&self, s: &str) -> f32 {
        s.chars().map(|c| self.advance(c).unwrap_or(0.0)).sum()
    }

    #[cfg(test)] // test helper
    pub fn len(&self) -> usize {
        self.glyphs.len()
    }

    #[cfg(test)] // test helper
    pub fn is_empty(&self) -> bool {
        self.glyphs.is_empty()
    }
}

/// Plain text of a text component as stored in 26.x NBT (string or compound) or as the older
/// JSON string form. Formatting codes (§x) are removed.
pub fn component_text(t: &crate::nbt::Tag) -> String {
    use crate::nbt::Tag;
    let s = match t {
        Tag::String(s) => {
            let tr = s.trim_start();
            if tr.starts_with('{') || tr.starts_with('[') || (tr.starts_with('"') && tr.ends_with('"') && tr.len() >= 2) {
                match serde_json::from_str::<Value>(tr) {
                    Ok(v) => json_text(&v),
                    Err(_) => s.clone(),
                }
            } else {
                s.clone()
            }
        }
        Tag::Compound(_) => {
            let mut out = t.get("text").and_then(Tag::as_str).map(String::from).or_else(|| t.get("translate").and_then(Tag::as_str).map(String::from)).unwrap_or_default();
            for e in t.get("extra").and_then(Tag::as_list).into_iter().flatten() {
                out.push_str(&component_text(e));
            }
            out
        }
        Tag::List(l) => l.iter().map(component_text).collect(),
        _ => String::new(),
    };
    strip_formatting(&s)
}

fn json_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(json_text).collect(),
        Value::Object(o) => {
            let mut out = o.get("text").and_then(Value::as_str).or_else(|| o.get("translate").and_then(Value::as_str)).unwrap_or("").to_string();
            for e in o.get("extra").and_then(Value::as_array).into_iter().flatten() {
                out.push_str(&json_text(e));
            }
            out
        }
        _ => String::new(),
    }
}

fn strip_formatting(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '§' {
            it.next();
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nbt::Tag;

    #[test]
    fn components() {
        assert_eq!(component_text(&Tag::String("Grand central".into())), "Grand central");
        assert_eq!(component_text(&Tag::String("\"quoted\"".into())), "quoted");
        assert_eq!(component_text(&Tag::String(r#"{"text":"a","extra":[{"text":"b"},"c"]}"#.into())), "abc");
        assert_eq!(component_text(&Tag::String("§4red§r text".into())), "red text");
        let c = Tag::Compound(vec![("text".into(), Tag::String("x".into())), ("extra".into(), Tag::List(vec![Tag::String("y".into())]))]);
        assert_eq!(component_text(&c), "xy");
    }

    #[test]
    fn vanilla_font_metrics() {
        let Some(j) = crate::world::find_client_jar("26.1.2") else { return };
        let mut a = Assets::empty();
        a.push(&j).unwrap();
        let f = Font::load(&a, "minecraft:default");
        assert!(f.len() > 500, "glyphs: {}", f.len());
        // Classic widths: 'i' is 1px + 1, 'A' 5px + 1, space 4.
        assert_eq!(f.advance('i'), Some(2.0));
        assert_eq!(f.advance('A'), Some(6.0));
        assert_eq!(f.advance(' '), Some(4.0));
        assert!(f.glyph('ü').is_some() && f.glyph('ß').is_some(), "umlauts");
        assert_eq!(f.glyph('A').unwrap().tex, "minecraft:font/ascii");
    }
}
