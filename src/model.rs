//! Blockstate → baked quads, using vanilla `blockstates/*.json` and `models/block/*.json`.
//!
//! Coordinates: block-local, 0..1 on each axis, Minecraft axes (X east, Y up, Z south).
//!
//! TODO(instancing): `Baked` is already position-independent; repeated shapes could be
//!   exported once as prototypes (UsdGeomPointInstancer) instead of merged into chunk meshes.

use crate::assets::{Assets, split_id};
use crate::biome::{Tint, TintKind, default_color, tint_of};
use crate::registry::BlockState;
use crate::textures::{Layer, MatKind, Materials};
use anyhow::Result;
use serde_json::Value;
use std::collections::HashMap;
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Dir {
    Down = 0,
    Up = 1,
    North = 2,
    South = 3,
    West = 4,
    East = 5,
}

impl Dir {
    pub const ALL: [Dir; 6] = [Dir::Down, Dir::Up, Dir::North, Dir::South, Dir::West, Dir::East];
    pub fn offset(self) -> (i32, i32, i32) {
        match self {
            Dir::Down => (0, -1, 0),
            Dir::Up => (0, 1, 0),
            Dir::North => (0, 0, -1),
            Dir::South => (0, 0, 1),
            Dir::West => (-1, 0, 0),
            Dir::East => (1, 0, 0),
        }
    }
    pub fn opposite(self) -> Dir {
        match self {
            Dir::Down => Dir::Up,
            Dir::Up => Dir::Down,
            Dir::North => Dir::South,
            Dir::South => Dir::North,
            Dir::West => Dir::East,
            Dir::East => Dir::West,
        }
    }
    pub fn parse(s: &str) -> Option<Dir> {
        Some(match s {
            "down" | "bottom" => Dir::Down,
            "up" | "top" => Dir::Up,
            "north" => Dir::North,
            "south" => Dir::South,
            "west" => Dir::West,
            "east" => Dir::East,
            _ => return None,
        })
    }
    pub fn vec(self) -> [f32; 3] {
        let (x, y, z) = self.offset();
        [x as f32, y as f32, z as f32]
    }
    pub fn from_vec(v: [f32; 3]) -> Option<Dir> {
        Dir::ALL.into_iter().find(|d| {
            let o = d.vec();
            (o[0] - v[0]).abs() < 1e-3 && (o[1] - v[1]).abs() < 1e-3 && (o[2] - v[2]).abs() < 1e-3
        })
    }
}

#[derive(Clone, Debug)]
pub struct Quad {
    /// Counter-clockwise when seen from the front (USD rightHanded orientation).
    pub pos: [[f32; 3]; 4],
    /// USD st (origin bottom-left).
    pub uv: [[f32; 2]; 4],
    pub normal: [f32; 3],
    pub mat: u32,
    pub cull: Option<Dir>,
    /// Greedy-merge key (axis-aligned full-cell face with unit UV tile), see greedy.rs.
    pub merge: Option<crate::greedy::MergeInfo>,
    /// Quad lies on the cube side `Dir` with this footprint (other two axes, 1/256 units).
    pub boundary: Option<(Dir, [u16; 4])>,
    /// Biome-tinted face: (template id, kind). `mat` is then the plains-coloured fallback.
    pub tint: Option<(u32, TintKind)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fluid {
    None,
    Water,
    Lava,
}

#[derive(Clone, Debug)]
pub struct Baked {
    pub quads: Vec<Quad>,
    /// Side `d` of the unit cube is fully covered by an opaque quad.
    pub full_opaque: [bool; 6],
    /// Side `d` is fully covered geometrically (any material).
    pub full_geom: [bool; 6],
    /// Fully opaque cube: hides all neighbour faces and blocks the visibility flood fill.
    pub opaque: bool,
    pub fluid: Fluid,
    /// Fluid material id (if fluid != None).
    pub fluid_mat: u32,
    /// Hide faces against the same block (glass, ice, slime, honey).
    pub self_cull: bool,
    pub name_id: u32,
    /// Non-air state that produced no geometry (block entities etc.).
    pub no_geometry: bool,
    /// Footprints of all quads lying on each cube side (see `Quad::boundary`) and whether that
    /// quad is opaque.
    pub side_faces: [Vec<([u16; 4], bool)>; 6],
    /// Coincident faces between two blocks of this type cancel (panes, bars, posts, glass…).
    /// False for leaves: like the game's fancy leaves, they keep their inner faces.
    pub join_same: bool,
    /// Distinct biome-tint templates used by this state (quads and fluid).
    pub tint_tpls: Vec<(u32, TintKind)>,
    /// Template for the fluid surface (water is biome-tinted).
    pub fluid_tint: Option<(u32, TintKind)>,
    /// Optional weighted random variants `(weight, quads)`. Empty when the blockstate has a single variant.
    pub variant_quads: Vec<(u32, Vec<Quad>)>,
}

#[derive(Clone)]
struct Applied {
    model: String,
    x: i32,
    y: i32,
    uvlock: bool,
}

struct ResolvedModel {
    textures: HashMap<String, String>,
    elements: Vec<Value>,
}

pub struct Baker<'a> {
    assets: &'a Assets,
    pub mats: Materials,
    flat: bool,
    blockstates: HashMap<String, Option<Rc<Value>>>,
    models: HashMap<String, Option<Rc<ResolvedModel>>>,
    names: HashMap<String, u32>,
    /// Biome-tint templates: texture layers (tex, biome-tinted?) and forced material kind.
    pub templates: Vec<(Vec<(String, bool)>, Option<MatKind>)>,
    /// Emissive materials for light blocks (off with --no-emission).
    pub emission: bool,
    tpl_index: HashMap<(Vec<(String, bool)>, Option<MatKind>), u32>,
}

const INVISIBLE: &[&str] = &["air", "cave_air", "void_air", "light", "barrier", "structure_void", "moving_piston"];

fn f3(v: Option<&Value>) -> Option<[f32; 3]> {
    let a = v?.as_array()?;
    Some([a.first()?.as_f64()? as f32, a.get(1)?.as_f64()? as f32, a.get(2)?.as_f64()? as f32])
}

fn norm_id(id: &str) -> String {
    let (ns, p) = split_id(id);
    format!("{ns}:{p}")
}

fn rot_variant(p: [f32; 3], x: i32, y: i32, center: f32) -> [f32; 3] {
    let [mut px, mut py, mut pz] = [p[0] - center, p[1] - center, p[2] - center];
    if x != 0 {
        let a = (x as f32).to_radians();
        let (s, c) = (a.sin().round(), a.cos().round());
        let (ny, nz) = (py * c + pz * s, -py * s + pz * c);
        py = ny;
        pz = nz;
    }
    if y != 0 {
        let a = (y as f32).to_radians();
        let (s, c) = (a.sin().round(), a.cos().round());
        let (nx, nz) = (px * c - pz * s, px * s + pz * c);
        px = nx;
        pz = nz;
    }
    [px + center, py + center, pz + center]
}

fn rotate_dir(d: Dir, x: i32, y: i32) -> Dir {
    let v = rot_variant(d.vec(), x, y, 0.0);
    Dir::from_vec(v).unwrap_or(d)
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn norm3(v: [f32; 3]) -> [f32; 3] {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-6);
    [v[0] / l, v[1] / l, v[2] / l]
}
fn face_uv_axes(d: Dir) -> ([f32; 3], [f32; 3]) {
    let c = face_corners(d, [0.0; 3], [16.0; 3]);
    (norm3(sub(c[3], c[0])), norm3(sub(c[1], c[0])))
}

/// Corners [TL, BL, BR, TR] of a face (model space 0..16), CCW seen from outside.
pub fn face_corners(d: Dir, f: [f32; 3], t: [f32; 3]) -> [[f32; 3]; 4] {
    match d {
        Dir::Down => [[f[0], f[1], t[2]], [f[0], f[1], f[2]], [t[0], f[1], f[2]], [t[0], f[1], t[2]]],
        Dir::Up => [[f[0], t[1], f[2]], [f[0], t[1], t[2]], [t[0], t[1], t[2]], [t[0], t[1], f[2]]],
        Dir::North => [[t[0], t[1], f[2]], [t[0], f[1], f[2]], [f[0], f[1], f[2]], [f[0], t[1], f[2]]],
        Dir::South => [[f[0], t[1], t[2]], [f[0], f[1], t[2]], [t[0], f[1], t[2]], [t[0], t[1], t[2]]],
        Dir::West => [[f[0], t[1], f[2]], [f[0], f[1], f[2]], [f[0], f[1], t[2]], [f[0], t[1], t[2]]],
        Dir::East => [[t[0], t[1], t[2]], [t[0], f[1], t[2]], [t[0], f[1], f[2]], [t[0], t[1], f[2]]],
    }
}

/// Minecraft's default UV rect for a face when "uv" is omitted.
pub fn default_uv(d: Dir, f: [f32; 3], t: [f32; 3]) -> [f32; 4] {
    match d {
        Dir::Down => [f[0], 16.0 - t[2], t[0], 16.0 - f[2]],
        Dir::Up => [f[0], f[2], t[0], t[2]],
        Dir::North => [16.0 - t[0], 16.0 - t[1], 16.0 - f[0], 16.0 - f[1]],
        Dir::South => [f[0], 16.0 - t[1], t[0], 16.0 - f[1]],
        Dir::West => [f[2], 16.0 - t[1], t[2], 16.0 - f[1]],
        Dir::East => [16.0 - t[2], 16.0 - t[1], 16.0 - f[2], 16.0 - f[1]],
    }
}

fn element_rotate(p: [f32; 3], rot: &Value) -> [f32; 3] {
    let origin = f3(rot.get("origin")).unwrap_or([8.0; 3]);
    let angle = rot.get("angle").and_then(Value::as_f64).unwrap_or(0.0) as f32;
    let axis = rot.get("axis").and_then(Value::as_str).unwrap_or("y");
    let rescale = rot.get("rescale").and_then(Value::as_bool).unwrap_or(false);
    if angle == 0.0 {
        return p;
    }
    let a = angle.to_radians();
    let (s, c) = (a.sin(), a.cos());
    let k = if rescale { 1.0 / c.abs() } else { 1.0 };
    let [x, y, z] = sub(p, origin);
    let r = match axis {
        "x" => [x, (y * c - z * s) * k, (y * s + z * c) * k],
        "z" => [(x * c - y * s) * k, (x * s + y * c) * k, z],
        _ => [(x * c + z * s) * k, y, (-x * s + z * c) * k],
    };
    [r[0] + origin[0], r[1] + origin[1], r[2] + origin[2]]
}

fn when_matches(when: &Value, s: &BlockState) -> bool {
    let Some(obj) = when.as_object() else { return true };
    if let Some(or) = obj.get("OR").and_then(Value::as_array) {
        return or.iter().any(|w| when_matches(w, s));
    }
    if let Some(and) = obj.get("AND").and_then(Value::as_array) {
        return and.iter().all(|w| when_matches(w, s));
    }
    obj.iter().all(|(k, v)| {
        let want = match v {
            Value::String(x) => x.clone(),
            Value::Bool(b) => b.to_string(),
            Value::Number(n) => n.to_string(),
            _ => return false,
        };
        let have = s.prop(k).unwrap_or("");
        want.split('|').any(|w| w == have)
    })
}

fn variant_key_matches(key: &str, s: &BlockState) -> bool {
    if key.is_empty() || key == "normal" {
        return true;
    }
    key.split(',').all(|kv| match kv.split_once('=') {
        Some((k, v)) => s.prop(k) == Some(v),
        None => false,
    })
}

fn applied_one(v: &Value) -> Option<Applied> {
    Some(Applied {
        model: norm_id(v.get("model")?.as_str()?),
        x: v.get("x").and_then(Value::as_i64).unwrap_or(0) as i32,
        y: v.get("y").and_then(Value::as_i64).unwrap_or(0) as i32,
        uvlock: v.get("uvlock").and_then(Value::as_bool).unwrap_or(false),
    })
}

fn applied_choices(v: &Value) -> Vec<(u32, Applied)> {
    if let Some(arr) = v.as_array() {
        arr.iter()
            .filter_map(|item| {
                let a = applied_one(item)?;
                let w = item.get("weight").and_then(Value::as_u64).unwrap_or(1).clamp(1, u32::MAX as u64) as u32;
                Some((w, a))
            })
            .collect()
    } else {
        applied_one(v).map(|a| vec![(1, a)]).unwrap_or_default()
    }
}

fn applied_from(v: &Value) -> Option<Applied> {
    let v = if let Some(a) = v.as_array() { a.first()? } else { v };
    applied_one(v)
}

impl<'a> Baker<'a> {
    pub fn new(assets: &'a Assets, mats: Materials) -> Self {
        let flat = assets.is_empty();
        Baker { assets, mats, flat, blockstates: HashMap::new(), models: HashMap::new(), names: HashMap::new(), templates: Vec::new(), tpl_index: HashMap::new(), emission: true }
    }

    fn name_id(&mut self, n: &str) -> u32 {
        let l = self.names.len() as u32;
        *self.names.entry(n.to_string()).or_insert(l)
    }

    fn blockstate(&mut self, name: &str) -> Option<Rc<Value>> {
        if let Some(v) = self.blockstates.get(name) {
            return v.clone();
        }
        let (ns, p) = split_id(name);
        let v = self.assets.read_json(&format!("assets/{ns}/blockstates/{p}.json")).map(Rc::new);
        self.blockstates.insert(name.to_string(), v.clone());
        v
    }

    fn model(&mut self, id: &str) -> Option<Rc<ResolvedModel>> {
        if let Some(m) = self.models.get(id) {
            return m.clone();
        }
        let mut textures = HashMap::new();
        let mut elements = None;
        let mut cur = Some(id.to_string());
        let mut depth = 0;
        while let Some(c) = cur.take() {
            depth += 1;
            if depth > 32 || c.contains("builtin/") {
                break;
            }
            let (ns, p) = split_id(&c);
            let Some(j) = self.assets.read_json(&format!("assets/{ns}/models/{p}.json")) else { break };
            if let Some(t) = j.get("textures").and_then(Value::as_object) {
                for (k, v) in t {
                    // Classic form: "all": "block/stone". 26.x also allows
                    // "all": {"sprite": "block/glass", "force_translucent": true}
                    // (glass, stained glass, panes, redstone dust).
                    let sprite = v.as_str().or_else(|| v.get("sprite").and_then(Value::as_str));
                    if let Some(s) = sprite {
                        textures.entry(k.clone()).or_insert_with(|| s.to_string());
                    }
                }
            }
            if elements.is_none()
                && let Some(e) = j.get("elements").and_then(Value::as_array)
            {
                elements = Some(e.clone());
            }
            cur = j.get("parent").and_then(Value::as_str).map(norm_id);
        }
        let r = if depth == 1 && textures.is_empty() && elements.is_none() { None } else { Some(Rc::new(ResolvedModel { textures, elements: elements.unwrap_or_default() })) };
        self.models.insert(id.to_string(), r.clone());
        r
    }

    fn resolve_tex(m: &ResolvedModel, t: &str) -> Option<String> {
        let mut cur = t.to_string();
        for _ in 0..16 {
            match cur.strip_prefix('#') {
                Some(k) => cur = m.textures.get(k)?.clone(),
                None => return Some(norm_id(&cur)),
            }
        }
        None
    }

    /// Returns weighted variant choices `(weight, applied_list)`.
    /// Single-variant blockstates and multipart blocks return a 1-element vec.
    fn applied_variants(&mut self, s: &BlockState) -> Vec<(u32, Vec<Applied>)> {
        let Some(bs) = self.blockstate(&s.name) else { return vec![] };
        if let Some(vars) = bs.get("variants").and_then(Value::as_object) {
            if let Some((_, v)) = vars.iter().find(|(k, _)| variant_key_matches(k, s)) {
                return applied_choices(v).into_iter().map(|(w, a)| (w, vec![a])).collect();
            }
            return vec![];
        }
        if let Some(parts) = bs.get("multipart").and_then(Value::as_array) {
            let mut out = Vec::new();
            for part in parts {
                let ok = part.get("when").map(|w| when_matches(w, s)).unwrap_or(true);
                if ok && let Some(a) = part.get("apply").and_then(applied_from) {
                    out.push(a);
                }
            }
            if !out.is_empty() {
                return vec![(1, out)];
            }
        }
        vec![]
    }

    fn fluid_of(s: &BlockState) -> Fluid {
        let n = s.short_name();
        if n == "water" || n == "bubble_column" || matches!(n, "kelp" | "kelp_plant" | "seagrass" | "tall_seagrass") || s.prop("waterlogged") == Some("true") {
            Fluid::Water
        } else if n == "lava" {
            Fluid::Lava
        } else {
            Fluid::None
        }
    }

    pub fn bake(&mut self, s: &BlockState) -> Result<Baked> {
        let short = s.short_name().to_string();
        let name_id = self.name_id(&s.name);
        let fluid = Self::fluid_of(s);
        let fluid_mat = match (fluid, self.flat) {
            (Fluid::Water, false) => {
                self.mats.get(self.assets, &[Layer { tex: "minecraft:block/water_still".into(), tint: Some(default_color(TintKind::Water)) }], Some(MatKind::Water))?
            }
            (Fluid::Lava, false) => self.mats.get_emit(
                self.assets,
                &[Layer { tex: "minecraft:block/lava_still".into(), tint: None }],
                Some(MatKind::Lava),
                self.emission.then_some(crate::light::Emit { mode: crate::light::EmitMode::Full, level: 15 }),
            )?,
            (Fluid::Water, true) => self.mats.flat("water", [0.25, 0.46, 0.89], MatKind::Water),
            (Fluid::Lava, true) => self.mats.flat("lava", [0.85, 0.4, 0.1], MatKind::Lava),
            _ => 0,
        };
        let mut quads = Vec::new();
        let mut variant_quads: Vec<(u32, Vec<Quad>)> = Vec::new();
        if INVISIBLE.contains(&short.as_str()) {
            // nothing
        } else if self.flat {
            if !matches!(short.as_str(), "water" | "lava" | "bubble_column") {
                let mat = self.mats.flat(&short, flat_color(&short), MatKind::Opaque);
                for d in Dir::ALL {
                    quads.push(self.make_quad(d, [0.0; 3], [16.0; 3], [0.0, 0.0, 16.0, 16.0], 0, mat, Some(d), None, 0, 0, false)?);
                }
            }
        } else {
            let choices = self.applied_variants(s);
            let multi = choices.len() > 1;
            for (ci, (w, apps)) in choices.into_iter().enumerate() {
                let mut vq = Vec::new();
                for a in &apps {
                    self.bake_model(a, s, &mut vq)?;
                }
                if ci == 0 {
                    quads = vq.clone();
                }
                if multi {
                    variant_quads.push((w, vq.into_iter().flatten().collect()));
                }
            }
            if quads.is_empty() && fluid == Fluid::None {
                // Block entities (chests, signs, beds, ...) have no JSON elements.
                if let Some(parts) = crate::entity::geometry(s) {
                    for p in &parts {
                        let mat = self.mats.get(self.assets, &p.layers, None)?;
                        for (pos, uv) in crate::entity::part_quads(p) {
                            let e1 = sub(pos[1], pos[0]);
                            let e2 = sub(pos[3], pos[0]);
                            let n = cross(e1, e2);
                            let l = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
                            let normal = [n[0] / l, n[1] / l, n[2] / l];
                            quads.push(Some(Quad { pos, uv, normal, mat, cull: None, merge: None, boundary: None, tint: None }));
                        }
                    }
                }
            }
            // Attachment block entities on blocks that also have JSON frame/stand geometry (bells, books).
            if let Some(parts) = crate::entity::attachment_geometry(s) {
                for p in &parts {
                    let mat = self.mats.get(self.assets, &p.layers, None)?;
                    for (pos, uv) in crate::entity::part_quads(p) {
                        let e1 = sub(pos[1], pos[0]);
                        let e2 = sub(pos[3], pos[0]);
                        let n = cross(e1, e2);
                        let l = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
                        if l > 1e-7 {
                            let normal = [n[0] / l, n[1] / l, n[2] / l];
                            quads.push(Some(Quad { pos, uv, normal, mat, cull: None, merge: None, boundary: None, tint: None }));
                        }
                    }
                }
            }
        }
        let mut quads: Vec<Quad> = quads.into_iter().flatten().collect();
        // Light-emitting blocks: emissive variants of their materials. If the block has a
        // dedicated "glowing" texture (furnace_front_on, jack_o_lantern, campfire fire), only
        // that one emits.
        let level = if self.flat || !self.emission { 0 } else { crate::light::light_level(s) };
        if level > 0 {
            let e = crate::light::Emit { mode: crate::light::emit_mode(s), level };
            let restricted = quads.iter().any(|q| self.mats.list[q.mat as usize].layers.iter().any(|l| crate::light::is_glow_texture(&l.tex)));
            for q in quads.iter_mut().chain(variant_quads.iter_mut().flat_map(|(_, v)| v.iter_mut())) {
                let (layers, force) = {
                    let m = &self.mats.list[q.mat as usize];
                    (m.layers.clone(), m.force)
                };
                if !restricted || layers.iter().any(|l| crate::light::is_glow_texture(&l.tex)) {
                    q.mat = self.mats.get_emit(self.assets, &layers, force, Some(e))?;
                }
            }
        }
        // Coverage of each cube side on a 16x16 grid (several quads may tile one side,
        // e.g. the back of a stair is two half-height quads).
        let mut cov_geom = [[false; 256]; 6];
        let mut cov_opaque = [[false; 256]; 6];
        for q in &quads {
            let Some(d) = q.cull else { continue };
            let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
            for p in &q.pos {
                for i in 0..3 {
                    lo[i] = lo[i].min(p[i]);
                    hi[i] = hi[i].max(p[i]);
                }
            }
            let e = 1e-4;
            let axis = match d {
                Dir::Down | Dir::Up => 1,
                Dir::North | Dir::South => 2,
                _ => 0,
            };
            let plane = if matches!(d, Dir::Up | Dir::South | Dir::East) { 1.0 } else { 0.0 };
            let on_plane = (lo[axis] - plane).abs() < e && (hi[axis] - plane).abs() < e;
            if !on_plane {
                continue;
            }
            let others: Vec<usize> = (0..3).filter(|&i| i != axis).collect();
            let r = |v: f32| ((v * 16.0) + 1e-3).floor().clamp(0.0, 16.0) as usize;
            let (a0, a1) = (r(lo[others[0]]), ((hi[others[0]] * 16.0) - 1e-3).ceil().clamp(0.0, 16.0) as usize);
            let (b0, b1) = (r(lo[others[1]]), ((hi[others[1]] * 16.0) - 1e-3).ceil().clamp(0.0, 16.0) as usize);
            let opaque_mat = self.mats.kind(q.mat) == MatKind::Opaque;
            for a in a0..a1 {
                for b in b0..b1 {
                    cov_geom[d as usize][a * 16 + b] = true;
                    if opaque_mat {
                        cov_opaque[d as usize][a * 16 + b] = true;
                    }
                }
            }
        }
        let full_geom: [bool; 6] = std::array::from_fn(|i| cov_geom[i].iter().all(|&c| c));
        let full_opaque: [bool; 6] = std::array::from_fn(|i| cov_opaque[i].iter().all(|&c| c));
        let opaque = full_opaque.iter().all(|&b| b);
        let self_cull = !opaque && (short.contains("glass") && !short.contains("pane") || short.ends_with("ice") || short == "slime_block" || short == "honey_block");
        let no_geometry = quads.is_empty() && fluid == Fluid::None && !INVISIBLE.contains(&short.as_str());
        let fluid_tint = (fluid == Fluid::Water && !self.flat).then(|| (self.template(vec![("minecraft:block/water_still".into(), true)], Some(MatKind::Water)), TintKind::Water));
        let mut tint_tpls: Vec<(u32, TintKind)> = quads.iter().chain(variant_quads.iter().flat_map(|(_, v)| v.iter())).filter_map(|q| q.tint).chain(fluid_tint).collect();
        tint_tpls.sort();
        tint_tpls.dedup();
        let mut side_faces: [Vec<([u16; 4], bool)>; 6] = Default::default();
        for q in &quads {
            if let Some((d, fp)) = q.boundary {
                side_faces[d as usize].push((fp, self.mats.kind(q.mat) == MatKind::Opaque));
            }
        }
        for v in &mut side_faces {
            v.sort();
            v.dedup();
        }
        Ok(Baked {
            quads,
            full_opaque,
            full_geom,
            opaque,
            fluid,
            fluid_mat,
            self_cull,
            name_id,
            no_geometry,
            side_faces,
            join_same: !short.contains("leaves"),
            tint_tpls,
            fluid_tint,
            variant_quads,
        })
    }

    fn bake_model(&mut self, a: &Applied, state: &BlockState, out: &mut Vec<Option<Quad>>) -> Result<()> {
        let block_tint = tint_of(state);
        let Some(m) = self.model(&a.model) else { return Ok(()) };
        // Group coplanar duplicate faces (same element box + rotation + side) so overlays
        // like grass_block_side_overlay are composited instead of z-fighting.
        struct Pending {
            dir: Dir,
            from: [f32; 3],
            to: [f32; 3],
            uv: [f32; 4],
            rot: i32,
            cull: Option<Dir>,
            erot: Option<Value>,
            layers: Vec<Layer>,
            /// per layer: tinted by biome?
            biome: Vec<bool>,
            kind: Option<TintKind>,
        }
        let mut pend: Vec<Pending> = Vec::new();
        let mut index: HashMap<String, usize> = HashMap::new();
        for el in &m.elements {
            let (Some(from), Some(to)) = (f3(el.get("from")), f3(el.get("to"))) else { continue };
            let erot = el.get("rotation").cloned();
            let Some(faces) = el.get("faces").and_then(Value::as_object) else { continue };
            for (dn, fv) in faces {
                let Some(dir) = Dir::parse(dn) else { continue };
                let Some(tex) = fv.get("texture").and_then(Value::as_str).and_then(|t| Self::resolve_tex(&m, t)) else { continue };
                let uv = fv
                    .get("uv")
                    .and_then(Value::as_array)
                    .and_then(|u| Some([u.first()?.as_f64()? as f32, u.get(1)?.as_f64()? as f32, u.get(2)?.as_f64()? as f32, u.get(3)?.as_f64()? as f32]))
                    .unwrap_or_else(|| default_uv(dir, from, to));
                let rot = fv.get("rotation").and_then(Value::as_i64).unwrap_or(0) as i32;
                let cull = fv.get("cullface").and_then(Value::as_str).and_then(Dir::parse);
                let tinted = fv.get("tintindex").and_then(Value::as_i64).is_some();
                let (tint, kind) = match (tinted, block_tint) {
                    (false, _) => (None, None),
                    (true, Tint::Fixed(c)) => (Some(c), None),
                    (true, Tint::Biome(k)) => (Some(default_color(k)), Some(k)),
                };
                let layer = Layer { tex, tint };
                let key = format!("{:?}{:?}{:?}{:?}", dir, from, to, erot);
                if let Some(&i) = index.get(&key) {
                    pend[i].layers.push(layer);
                    pend[i].biome.push(kind.is_some());
                    pend[i].kind = pend[i].kind.or(kind);
                } else {
                    index.insert(key, pend.len());
                    pend.push(Pending { dir, from, to, uv, rot, cull, erot: erot.clone(), layers: vec![layer], biome: vec![kind.is_some()], kind });
                }
            }
        }
        for p in pend {
            let mat = self.mats.get(self.assets, &p.layers, None)?;
            let mut q = self.make_quad(p.dir, p.from, p.to, p.uv, p.rot, mat, p.cull, p.erot.as_ref(), a.x, a.y, a.uvlock)?;
            if let (Some(q), Some(k)) = (q.as_mut(), p.kind) {
                let spec: Vec<(String, bool)> = p.layers.iter().zip(&p.biome).map(|(l, &b)| (l.tex.clone(), b)).collect();
                q.tint = Some((self.template(spec, None), k));
            }
            out.push(q);
        }
        Ok(())
    }

    fn template(&mut self, spec: Vec<(String, bool)>, force: Option<MatKind>) -> u32 {
        let key = (spec, force);
        if let Some(&i) = self.tpl_index.get(&key) {
            return i;
        }
        let i = self.templates.len() as u32;
        self.templates.push(key.clone());
        self.tpl_index.insert(key, i);
        i
    }

    #[allow(clippy::too_many_arguments)]
    fn make_quad(
        &self,
        dir: Dir,
        from: [f32; 3],
        to: [f32; 3],
        uv: [f32; 4],
        rot: i32,
        mat: u32,
        cull: Option<Dir>,
        erot: Option<&Value>,
        vx: i32,
        vy: i32,
        uvlock: bool,
    ) -> Result<Option<Quad>> {
        let corners = face_corners(dir, from, to);
        let uvl = [[uv[0], uv[1]], [uv[0], uv[3]], [uv[2], uv[3]], [uv[2], uv[1]]];
        let shift = (rot.rem_euclid(360) / 90) as usize;
        let uv_basis = (uvlock && (vx != 0 || vy != 0)).then(|| {
            let (ou, ov) = face_uv_axes(dir);
            let um = rot_variant(ou, vx, vy, 0.0);
            let vm = rot_variant(ov, vx, vy, 0.0);
            let rdir = rotate_dir(dir, vx, vy);
            let (uw, vw) = face_uv_axes(rdir);
            (um, vm, uw, vw)
        });
        let mut pos = [[0f32; 3]; 4];
        let mut st = [[0f32; 2]; 4];
        for i in 0..4 {
            let mut p = corners[i];
            if let Some(r) = erot {
                p = element_rotate(p, r);
            }
            p = rot_variant(p, vx, vy, 8.0);
            pos[i] = [p[0] / 16.0, p[1] / 16.0, p[2] / 16.0];
            let u = uvl[(i + shift) % 4];
            let u = if let Some((um, vm, uw, vw)) = uv_basis {
                let (du, dv) = (u[0] - 8.0, u[1] - 8.0);
                [8.0 + dot(um, uw) * du + dot(vm, uw) * dv, 8.0 + dot(um, vw) * du + dot(vm, vw) * dv]
            } else {
                u
            };
            st[i] = [u[0] / 16.0, 1.0 - u[1] / 16.0];
        }
        let n = cross(sub(pos[1], pos[0]), sub(pos[3], pos[0]));
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        if len < 1e-7 {
            return Ok(None); // degenerate (zero-thickness face of a flat element)
        }
        let normal = [n[0] / len, n[1] / len, n[2] / len];
        let cull = cull.map(|c| rotate_dir(c, vx, vy));
        let merge = crate::greedy::merge_info(&pos, &st, normal);
        let boundary = boundary_of(&pos, normal);
        Ok(Some(Quad { pos, uv: st, normal, mat, cull, merge, boundary, tint: None }))
    }
}

/// If the quad lies on the cube side its normal points to, return that side and the
/// quad's footprint in the other two axes (quantised to 1/256 block).
pub fn boundary_of(pos: &[[f32; 3]; 4], normal: [f32; 3]) -> Option<(Dir, [u16; 4])> {
    let d = Dir::from_vec([normal[0].round(), normal[1].round(), normal[2].round()])?;
    if normal.iter().map(|v| v.abs()).fold(0.0, f32::max) < 0.999 {
        return None;
    }
    let k = match d {
        Dir::West | Dir::East => 0,
        Dir::Down | Dir::Up => 1,
        _ => 2,
    };
    let plane = if matches!(d, Dir::Up | Dir::South | Dir::East) { 1.0 } else { 0.0 };
    if pos.iter().any(|p| (p[k] - plane).abs() > 1e-5) {
        return None;
    }
    let (i, j) = crate::greedy::others(k);
    let q = |v: f32| (v * 256.0).round().clamp(0.0, 65535.0) as u16;
    let lo_i = pos.iter().map(|p| p[i]).fold(f32::MAX, f32::min);
    let hi_i = pos.iter().map(|p| p[i]).fold(f32::MIN, f32::max);
    let lo_j = pos.iter().map(|p| p[j]).fold(f32::MAX, f32::min);
    let hi_j = pos.iter().map(|p| p[j]).fold(f32::MIN, f32::max);
    Some((d, [q(lo_i), q(hi_i), q(lo_j), q(hi_j)]))
}

/// Deterministic flat colour per block name for the no-assets fallback.
fn flat_color(name: &str) -> [f32; 3] {
    let known: &[(&str, [f32; 3])] = &[
        ("grass_block", [0.37, 0.6, 0.25]),
        ("dirt", [0.53, 0.38, 0.26]),
        ("stone", [0.5, 0.5, 0.5]),
        ("sand", [0.86, 0.81, 0.6]),
        ("leaves", [0.25, 0.5, 0.15]),
        ("log", [0.4, 0.3, 0.18]),
        ("planks", [0.66, 0.53, 0.33]),
        ("snow", [0.95, 0.97, 0.98]),
        ("deepslate", [0.3, 0.3, 0.32]),
        ("gravel", [0.52, 0.5, 0.49]),
    ];
    if let Some((_, c)) = known.iter().find(|(k, _)| name.contains(k)) {
        return *c;
    }
    let h = name.bytes().fold(2166136261u32, |h, b| (h ^ b as u32).wrapping_mul(16777619));
    [((h & 0xff) as f32 / 255.0) * 0.6 + 0.2, (((h >> 8) & 0xff) as f32 / 255.0) * 0.6 + 0.2, (((h >> 16) & 0xff) as f32 / 255.0) * 0.6 + 0.2]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variant_rotation_matches_minecraft() {
        // y=90 turns north into east (clockwise seen from above).
        assert_eq!(rotate_dir(Dir::North, 0, 90), Dir::East);
        assert_eq!(rotate_dir(Dir::East, 0, 90), Dir::South);
        // x=270 turns north into up (piston facing=up), x=90 north into down.
        assert_eq!(rotate_dir(Dir::North, 270, 0), Dir::Up);
        assert_eq!(rotate_dir(Dir::North, 90, 0), Dir::Down);
        // Log axis=x uses x=90,y=90: the column (up) must end up along X.
        let d = rotate_dir(Dir::Up, 90, 90);
        assert!(d == Dir::East || d == Dir::West);
        assert_eq!(rotate_dir(Dir::Up, 0, 180), Dir::Up);
    }

    #[test]
    fn face_winding_points_outward() {
        for d in Dir::ALL {
            let c = face_corners(d, [0.0; 3], [16.0; 3]);
            let n = cross(sub(c[1], c[0]), sub(c[3], c[0]));
            let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            let n = [n[0] / len, n[1] / len, n[2] / len];
            assert_eq!(Dir::from_vec(n), Some(d), "{d:?}");
        }
    }

    #[test]
    fn multipart_when() {
        let s = BlockState { name: "minecraft:oak_fence".into(), props: vec![("east".into(), "true".into()), ("north".into(), "false".into())] };
        assert!(when_matches(&serde_json::json!({"east": "true"}), &s));
        assert!(!when_matches(&serde_json::json!({"north": "true"}), &s));
        assert!(when_matches(&serde_json::json!({"north": "true|false"}), &s));
        assert!(when_matches(&serde_json::json!({"OR": [{"north": "true"}, {"east": "true"}]}), &s));
        assert!(variant_key_matches("east=true,north=false", &s));
        assert!(!variant_key_matches("east=false", &s));
        assert!(variant_key_matches("", &s));
    }

    fn jar() -> Option<Assets> {
        let j = crate::world::find_client_jar("26.1.2")?;
        let mut a = Assets::empty();
        a.push(&j).ok()?;
        Some(a)
    }

    fn st(name: &str, props: &[(&str, &str)]) -> BlockState {
        let mut p: Vec<(String, String)> = props.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
        p.sort();
        BlockState { name: format!("minecraft:{name}"), props: p }
    }

    #[test]
    fn bake_real_models() {
        let Some(assets) = jar() else {
            eprintln!("client jar not found, skipping");
            return;
        };
        let dir = std::env::temp_dir().join(format!("duerer_test_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("textures")).unwrap();
        let mats = Materials::new(dir.clone(), 1);
        let mut b = Baker::new(&assets, mats);

        let stone = b.bake(&st("stone", &[])).unwrap();
        assert_eq!(stone.quads.len(), 6);
        assert!(stone.opaque);

        let leaves = b.bake(&st("oak_leaves", &[("distance", "1"), ("persistent", "false"), ("waterlogged", "false")])).unwrap();
        assert_eq!(leaves.quads.len(), 6);
        assert!(!leaves.opaque);
        assert_eq!(b.mats.kind(leaves.quads[0].mat), MatKind::Cutout);

        // Grass: side overlay composited -> still 6 quads, no coplanar duplicates.
        let grass = b.bake(&st("grass_block", &[("snowy", "false")])).unwrap();
        assert_eq!(grass.quads.len(), 6, "overlay must be merged");
        assert!(grass.opaque);

        let slab = b.bake(&st("oak_slab", &[("type", "bottom"), ("waterlogged", "false")])).unwrap();
        assert!(slab.full_opaque[Dir::Down as usize]);
        assert!(!slab.full_opaque[Dir::Up as usize]);
        assert!(!slab.opaque);

        let flower = b.bake(&st("poppy", &[])).unwrap();
        assert_eq!(flower.quads.len(), 4);
        assert!(flower.quads.iter().all(|q| q.cull.is_none()));

        let water = b.bake(&st("water", &[("level", "0")])).unwrap();
        assert_eq!(water.fluid, Fluid::Water);
        assert!(water.quads.is_empty() && !water.no_geometry);

        // light blocks
        let torch = b.bake(&st("torch", &[])).unwrap();
        let m = &b.mats.list[torch.quads[0].mat as usize];
        assert!(m.emissive.as_ref().is_some_and(|(_, k)| *k > 4.0), "torch emits with a small-area boost: {:?}", m.emissive);
        let gs = b.bake(&st("glowstone", &[])).unwrap();
        let k = b.mats.list[gs.quads[0].mat as usize].emissive.as_ref().unwrap().1;
        assert!((k - 4.0).abs() < 1e-3, "full-bright level 15 = light_strength: {k}");
        let fur = b.bake(&st("furnace", &[("facing", "north"), ("lit", "true")])).unwrap();
        let emitting: Vec<&str> = fur.quads.iter().filter(|q| b.mats.list[q.mat as usize].emissive.is_some()).map(|q| b.mats.list[q.mat as usize].name.as_str()).collect();
        assert_eq!(emitting.len(), 1, "only the lit front emits: {emitting:?}");
        let off = b.bake(&st("furnace", &[("facing", "north"), ("lit", "false")])).unwrap();
        assert!(off.quads.iter().all(|q| b.mats.list[q.mat as usize].emissive.is_none()));
        let jack = b.bake(&st("jack_o_lantern", &[("facing", "north")])).unwrap();
        assert_eq!(jack.quads.iter().filter(|q| b.mats.list[q.mat as usize].emissive.is_some()).count(), 1, "only the face glows");

        // 26.x object-form textures ({"sprite": ..., "force_translucent": true})
        let glass = b.bake(&st("glass", &[])).unwrap();
        assert_eq!(glass.quads.len(), 6, "glass must have geometry");
        assert_eq!(b.mats.kind(glass.quads[0].mat), MatKind::Cutout);
        assert!(glass.self_cull && !glass.opaque);
        let sg = b.bake(&st("light_blue_stained_glass", &[])).unwrap();
        assert_eq!(b.mats.kind(sg.quads[0].mat), MatKind::Translucent);
        let pane = b.bake(&st("glass_pane", &[("east", "true"), ("north", "false"), ("south", "false"), ("west", "true"), ("waterlogged", "false")])).unwrap();
        assert!(!pane.quads.is_empty(), "glass pane must have geometry");
        let dust = b.bake(&st("redstone_wire", &[("east", "side"), ("north", "none"), ("power", "0"), ("south", "none"), ("west", "side")])).unwrap();
        assert!(!dust.quads.is_empty(), "redstone wire must have geometry");

        let chest = b.bake(&st("chest", &[("facing", "north"), ("type", "single"), ("waterlogged", "false")])).unwrap();
        assert!(!chest.no_geometry && chest.quads.len() == 18, "chest = 3 boxes: {}", chest.quads.len());
        assert!(b.mats.list[chest.quads[0].mat as usize].name.contains("entity_chest_normal"));

        // Stairs facing east: the full back face is east (+X).
        let stairs = b.bake(&st("oak_stairs", &[("facing", "east"), ("half", "bottom"), ("shape", "straight"), ("waterlogged", "false")])).unwrap();
        assert!(stairs.full_opaque[Dir::East as usize], "{:?}", stairs.full_opaque);
        assert!(!stairs.full_opaque[Dir::West as usize]);
        assert!(stairs.full_opaque[Dir::Down as usize]);

        // Log axis=x: bark on north/south/up/down, end texture on east/west.
        let log = b.bake(&st("oak_log", &[("axis", "x")])).unwrap();
        assert!(log.opaque);
        let east = log.quads.iter().find(|q| q.cull == Some(Dir::East)).unwrap();
        assert!(b.mats.list[east.mat as usize].name.contains("oak_log_top"));

        // Weighted variants (stone has 4 rotated variants in vanilla)
        let stone_multi = b.bake(&st("stone", &[])).unwrap();
        assert!(stone_multi.variant_quads.len() >= 2, "stone has multiple weighted variants: {}", stone_multi.variant_quads.len());

        // uvlock: true keeps top-face UVs world-aligned across y=90 rotation
        let q_no_lock = b.make_quad(Dir::Up, [0.0; 3], [16.0; 3], [0.0, 0.0, 16.0, 16.0], 0, 0, Some(Dir::Up), None, 0, 90, false).unwrap().unwrap();
        let q_uvlock = b.make_quad(Dir::Up, [0.0; 3], [16.0; 3], [0.0, 0.0, 16.0, 16.0], 0, 0, Some(Dir::Up), None, 0, 90, true).unwrap().unwrap();
        assert_ne!(q_no_lock.uv, q_uvlock.uv);
        // Corner 1 of unrotated Up was (0, 16, 16), which moves under y=90 to (0, 16, 0) = world TL -> uvlock maps it to (0, 1)
        assert_eq!(q_uvlock.uv, [[1.0, 1.0], [0.0, 1.0], [0.0, 0.0], [1.0, 0.0]]);

        let _ = std::fs::remove_dir_all(dir);
    }
}
