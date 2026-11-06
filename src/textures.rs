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
    /// Cutout + emissive (glowing sign text).
    Glow,
}

#[derive(Clone, Debug)]
pub struct Material {
    pub name: String,
    /// Path relative to the output root, e.g. "textures/stone.png". None = flat colour.
    pub file: Option<String>,
    pub kind: MatKind,
    /// Average colour (linear-ish sRGB 0..1), used as displayColor and flat fallback.
    pub color: [f32; 3],
    /// Layer stack and forced kind this material was made from (to derive emissive variants).
    pub layers: Vec<Layer>,
    pub force: Option<MatKind>,
    /// Emission texture (relative path) and strength multiplier.
    pub emissive: Option<(String, f32)>,
    /// Alpha coverage of the texture (0..1): share of visible texels (cutout) or mean alpha
    /// (translucent); 1 for opaque and flat materials. Used for Gaussian-splat opacity.
    pub coverage: f32,
}

pub struct Materials {
    map: HashMap<(Vec<Layer>, Option<MatKind>, Option<crate::light::Emit>), u32>,
    /// Emission strength for a light level 15 full-bright surface (`--light-strength`).
    pub light_strength: f32,
    pub list: Vec<Material>,
    images: HashMap<String, Option<RgbaImage>>,
    names: HashSet<String>,
    out_root: PathBuf,
    scale: u32,
    pub missing_textures: Vec<String>,
    pub animated_cropped: Vec<String>,
}

/// Emission texture for a material: all visible pixels (Full) or only the bright ones (Masked,
/// luminance >= 65 % of the brightest pixel). Returns the image and the emitting fraction of the
/// whole texture area.
pub fn emission_image(img: &RgbaImage, mode: crate::light::EmitMode) -> (RgbaImage, f32) {
    let lum = |p: &image::Rgba<u8>| 0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32;
    let max = img.pixels().filter(|p| p[3] > 0).map(lum).fold(0.0, f32::max);
    let mut out = RgbaImage::new(img.width(), img.height());
    let mut n = 0u32;
    for (o, p) in out.pixels_mut().zip(img.pixels()) {
        let on = p[3] > 0 && (mode == crate::light::EmitMode::Full || lum(p) >= 0.65 * max);
        *o = if on {
            n += 1;
            image::Rgba([p[0], p[1], p[2], 255])
        } else {
            image::Rgba([0, 0, 0, 255])
        };
    }
    (out, n as f32 / (img.width() * img.height()).max(1) as f32)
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
            light_strength: 4.0,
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
        let k = (vec![Layer { tex: format!("flat:{key}"), tint: None }], Some(kind), None);
        if let Some(&id) = self.map.get(&k) {
            return id;
        }
        let name = self.unique_name(key);
        let id = self.list.len() as u32;
        self.list.push(Material { name, file: None, kind, color, layers: vec![], force: Some(kind), emissive: None, coverage: 1.0 });
        self.map.insert(k, id);
        id
    }

    /// Get or create the material for a layer stack. `force` overrides the kind
    /// detected from alpha (used for water and lava).
    pub fn get(&mut self, assets: &Assets, layers: &[Layer], force: Option<MatKind>) -> Result<u32> {
        self.get_emit(assets, layers, force, None)
    }

    /// Like `get`, plus an emission spec for light-emitting blocks.
    pub fn get_emit(&mut self, assets: &Assets, layers: &[Layer], force: Option<MatKind>, emit: Option<crate::light::Emit>) -> Result<u32> {
        let key = (layers.to_vec(), force, emit);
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
            Some(MatKind::Glow) => name_base = format!("glow_{name_base}"),
            _ => {}
        }
        // Layer stacks (banners with many patterns) can exceed filename limits: shorten + hash.
        if name_base.len() > 64 {
            let h = name_base.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
            let cut: String = name_base.chars().take(48).collect();
            name_base = format!("{cut}_h{:08x}", h as u32);
        }
        if let Some(e) = emit {
            name_base.push_str(&format!("_l{}", e.level));
        }
        let name = self.unique_name(&name_base);
        let id = self.list.len() as u32;
        let mat = match base {
            None => Material { name, file: None, kind: force.unwrap_or(MatKind::Opaque), color: [1.0, 0.0, 1.0], layers: layers.to_vec(), force, emissive: None, coverage: 1.0 },
            Some(img) => {
                let (mut sum, mut n) = ([0f64; 3], 0f64);
                let (mut any_partial, mut any_zero) = (false, false);
                let (mut alpha_sum, mut texels) = (0f64, 0f64);
                for p in img.pixels() {
                    alpha_sum += p[3] as f64 / 255.0;
                    texels += 1.0;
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
                let coverage = match kind {
                    MatKind::Cutout | MatKind::Glow => (n / texels.max(1.0)) as f32,
                    MatKind::Translucent => (alpha_sum / texels.max(1.0)) as f32,
                    _ => 1.0,
                };
                let rel = format!("textures/{name}.png");
                let out = self.out_root.join(&rel);
                let up = |i: &RgbaImage| -> RgbaImage {
                    if self.scale > 1 {
                        image::imageops::resize(i, i.width() * self.scale, i.height() * self.scale, image::imageops::FilterType::Nearest)
                    } else {
                        i.clone()
                    }
                };
                let emissive = match emit {
                    Some(e) => {
                        let (eimg, frac) = emission_image(&img, e.mode);
                        if frac > 0.0 {
                            // Small glowing areas (torch flame) get a boost so their light output
                            // is closer to the game's, where only the light level counts.
                            let boost = match e.mode {
                                crate::light::EmitMode::Full => 1.0,
                                crate::light::EmitMode::Masked => (0.25 / frac).clamp(1.0, 30.0),
                            };
                            let erel = format!("textures/{name}_emit.png");
                            up(&eimg).save(self.out_root.join(&erel))?;
                            Some((erel, self.light_strength * e.level as f32 / 15.0 * boost))
                        } else {
                            None
                        }
                    }
                    None => None,
                };
                up(&img).save(&out)?;
                Material { name, file: Some(rel), kind, color, layers: layers.to_vec(), force, emissive, coverage }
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
