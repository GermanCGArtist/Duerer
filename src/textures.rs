//! Texture loading, tint baking, overlay compositing and material registry.
//!
//! A material is identified by an ordered list of texture layers (base first,
//! overlays after, each with an optional baked tint). Minecraft draws e.g. the grass
//! side overlay as a second coplanar quad; coplanar quads z-fight in a path tracer,
//! so we composite them into one texture instead.
//!
//! TODO(biome-tint): tints are fixed "plains-like" colours baked into the PNG.
//!   Per-biome tint should become a per-vertex `displayColor` primvar multiplied in
//!   the shader (keeps one texture per block).
//! TODO(animated): animated textures (strips with .mcmeta) are cropped to frame 0.
//!   Later: write all frames + a time-sampled `inputs:file` or a UDIM-like sequence
//!   so Caeser timelapses can animate water/lava/fire.

use crate::assets::{split_id, Assets};
use anyhow::Result;
use image::RgbaImage;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Layer {
    /// e.g. "minecraft:block/stone"
    pub tex: String,
    pub tint: Option<[u8; 3]>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum MatKind {
    Opaque,
    /// Binary alpha (leaves, plants, glass panes with holes): opacityThreshold 0.5.
    Cutout,
    /// Partial alpha (stained glass, ice, slime).
    Translucent,
    Water,
    Lava,
}

#[derive(Clone, Debug)]
pub struct Material {
    pub name: String,
    /// Path relative to the output root, e.g. "textures/stone.png". None = flat colour.
    pub file: Option<String>,
    pub kind: MatKind,
    /// Average colour (linear-ish sRGB 0..1), used as displayColor and flat fallback.
    pub color: [f32; 3],
}

pub struct Materials {
    map: HashMap<(Vec<Layer>, Option<MatKind>), u32>,
    pub list: Vec<Material>,
    images: HashMap<String, Option<RgbaImage>>,
    names: HashSet<String>,
    out_root: PathBuf,
    scale: u32,
    pub missing_textures: Vec<String>,
    pub animated_cropped: Vec<String>,
}

pub fn sanitize(s: &str) -> String {
    let mut o: String = s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect();
    if o.is_empty() || o.as_bytes()[0].is_ascii_digit() {
        o.insert_str(0, "m_");
    }
    o
}

fn short_tex(t: &str) -> &str {
    let (_, p) = split_id(t);
    p.strip_prefix("block/").unwrap_or(p)
}

impl Materials {
    pub fn new(out_root: PathBuf, scale: u32) -> Self {
        Materials {
            map: HashMap::new(),
            list: Vec::new(),
            images: HashMap::new(),
            names: HashSet::new(),
            out_root,
            scale: scale.max(1),
            missing_textures: Vec::new(),
            animated_cropped: Vec::new(),
        }
    }

    fn unique_name(&mut self, base: &str) -> String {
        let base = sanitize(base);
        let mut n = base.clone();
        let mut i = 2;
        while self.names.contains(&n) {
            n = format!("{base}_{i}");
            i += 1;
        }
        self.names.insert(n.clone());
        n
    }

    fn load(&mut self, assets: &Assets, tex: &str) -> Option<RgbaImage> {
        if let Some(i) = self.images.get(tex) {
            return i.clone();
        }
        let (ns, p) = split_id(tex);
        let path = format!("assets/{ns}/textures/{p}.png");
        let img = assets.read(&path).and_then(|b| image::load_from_memory(&b).ok()).map(|i| i.to_rgba8());
        let img = img.map(|mut i| {
            let (w, h) = i.dimensions();
            if h > w && h % w == 0 {
                // Animated strip: keep the first frame.
                self.animated_cropped.push(tex.to_string());
                i = image::imageops::crop_imm(&i, 0, 0, w, w).to_image();
            }
            i
        });
        if img.is_none() {
            self.missing_textures.push(tex.to_string());
        }
        self.images.insert(tex.to_string(), img.clone());
        img
    }

    /// Flat-colour material (no texture). Used when no assets are available.
    pub fn flat(&mut self, key: &str, color: [f32; 3], kind: MatKind) -> u32 {
        let k = (vec![Layer { tex: format!("flat:{key}"), tint: None }], Some(kind));
        if let Some(&id) = self.map.get(&k) {
            return id;
        }
        let name = self.unique_name(key);
        let id = self.list.len() as u32;
        self.list.push(Material { name, file: None, kind, color });
        self.map.insert(k, id);
        id
    }

    /// Get or create the material for a layer stack. `force` overrides the kind
    /// detected from alpha (used for water and lava).
    pub fn get(&mut self, assets: &Assets, layers: &[Layer], force: Option<MatKind>) -> Result<u32> {
        let key = (layers.to_vec(), force);
        if let Some(&id) = self.map.get(&key) {
            return Ok(id);
        }
        let mut base: Option<RgbaImage> = None;
        for l in layers {
            let Some(mut img) = self.load(assets, &l.tex) else { continue };
            if let Some(t) = l.tint {
                for p in img.pixels_mut() {
                    for c in 0..3 {
                        p[c] = ((p[c] as u32 * t[c] as u32) / 255) as u8;
                    }
                }
            }
            base = Some(match base {
                None => img,
                Some(mut b) => {
                    if img.dimensions() != b.dimensions() {
                        img = image::imageops::resize(&img, b.width(), b.height(), image::imageops::FilterType::Nearest);
                    }
                    for (d, s) in b.pixels_mut().zip(img.pixels()) {
                        let a = s[3] as u32;
                        for c in 0..3 {
                            d[c] = ((s[c] as u32 * a + d[c] as u32 * (255 - a)) / 255) as u8;
                        }
                        d[3] = d[3].max(s[3]);
                    }
                    b
                }
            });
        }
        let mut name_base = layers.iter().map(|l| short_tex(&l.tex).replace('/', "_")).collect::<Vec<_>>().join("__");
        if let Some(t) = layers.iter().rev().find_map(|l| l.tint) {
            name_base.push_str(&format!("_t{:02x}{:02x}{:02x}", t[0], t[1], t[2]));
        }
        match force {
            Some(MatKind::Water) => name_base = format!("water_{name_base}"),
            Some(MatKind::Lava) => name_base = format!("lava_{name_base}"),
            _ => {}
        }
        let name = self.unique_name(&name_base);
        let id = self.list.len() as u32;
        let mat = match base {
            None => Material { name, file: None, kind: force.unwrap_or(MatKind::Opaque), color: [1.0, 0.0, 1.0] },
            Some(img) => {
                let (mut sum, mut n) = ([0f64; 3], 0f64);
                let (mut any_partial, mut any_zero) = (false, false);
                for p in img.pixels() {
                    match p[3] {
                        0 => any_zero = true,
                        255 => {}
                        _ => any_partial = true,
                    }
                    if p[3] > 0 {
                        for c in 0..3 {
                            sum[c] += p[c] as f64;
                        }
                        n += 1.0;
                    }
                }
                let kind = force.unwrap_or(if any_partial {
                    MatKind::Translucent
                } else if any_zero {
                    MatKind::Cutout
                } else {
                    MatKind::Opaque
                });
                let color = if n > 0.0 { [(sum[0] / n / 255.0) as f32, (sum[1] / n / 255.0) as f32, (sum[2] / n / 255.0) as f32] } else { [0.5; 3] };
                let rel = format!("textures/{name}.png");
                let out = self.out_root.join(&rel);
                let img = if self.scale > 1 {
                    image::imageops::resize(&img, img.width() * self.scale, img.height() * self.scale, image::imageops::FilterType::Nearest)
                } else {
                    img
                };
                img.save(&out)?;
                Material { name, file: Some(rel), kind, color }
            }
        };
        self.list.push(mat);
        self.map.insert(key, id);
        Ok(id)
    }

    pub fn kind(&self, id: u32) -> MatKind {
        self.list[id as usize].kind
    }
}

/// Fixed tint colours (roughly plains biome). See TODO(biome-tint).
pub fn tint_for_block(short_name: &str) -> [u8; 3] {
    const GRASS: [u8; 3] = [0x91, 0xBD, 0x59];
    const FOLIAGE: [u8; 3] = [0x77, 0xAB, 0x2F];
    match short_name {
        n if n.contains("birch_leaves") => [0x80, 0xA7, 0x55],
        n if n.contains("spruce_leaves") => [0x61, 0x99, 0x61],
        n if n.contains("leaves") || n.contains("vine") && !n.contains("cave") && !n.contains("weeping") && !n.contains("twisting") => FOLIAGE,
        "lily_pad" => [0x20, 0x80, 0x30],
        "redstone_wire" => [0x9A, 0x10, 0x10],
        n if n.contains("stem") => [0xC6, 0xB8, 0x2C],
        n if n.contains("water") || n == "bubble_column" => [0x3F, 0x76, 0xE4],
        _ => GRASS,
    }
}
