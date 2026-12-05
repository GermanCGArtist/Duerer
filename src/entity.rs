//! Block entities: geometry for blocks the game draws with entity renderers (no JSON
//! elements). Mirrors the vanilla model definitions: `ModelPart.Cube` UV unwrap, part
//! offsets/rotations, and each renderer's pose stack (translate/rotate/scale), so the vanilla
//! entity textures land where the game puts them.
//!
//! Covered: chests (normal, trapped, ender, copper; single/left/right), standing and wall signs,
//! hanging signs (ceiling and wall), beds, shulker boxes, mob/player heads (standing and wall),
//! banners (standing and wall), decorated pots, conduits, bells, and lectern/enchanting books.
//! Approximations / TODO(block-entities):
//!   * player head skins (NBT) are not read (Steve skin is used),
//!   * dragon/piglin heads,
//!   * lid/flag/bell/book animation states are rest poses.
//!   * TODO(instancing): these shapes repeat a lot; they are prime candidates for prototypes.

use crate::registry::BlockState;
use crate::textures::Layer;

type V3 = [f32; 3];
type M3 = [[f32; 3]; 3];

const I3: M3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

fn mm(a: &M3, b: &M3) -> M3 {
    let mut r = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            r[i][j] = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    r
}
fn mv(a: &M3, v: V3) -> V3 {
    [0, 1, 2].map(|i| a[i][0] * v[0] + a[i][1] * v[1] + a[i][2] * v[2])
}
/// Right-handed rotations (JOML convention, as in the game's Axis.XP/YP/ZP).
fn rx(deg: f32) -> M3 {
    let (s, c) = deg.to_radians().sin_cos();
    [[1.0, 0.0, 0.0], [0.0, c, -s], [0.0, s, c]]
}
fn ry(deg: f32) -> M3 {
    let (s, c) = deg.to_radians().sin_cos();
    [[c, 0.0, s], [0.0, 1.0, 0.0], [-s, 0.0, c]]
}
fn rz(deg: f32) -> M3 {
    let (s, c) = deg.to_radians().sin_cos();
    [[c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0]]
}

/// Affine transform like the game's PoseStack (post-multiplied).
#[derive(Clone, Copy)]
pub struct Pose {
    m: M3,
    t: V3,
}

impl Pose {
    pub fn id() -> Self {
        Pose { m: I3, t: [0.0; 3] }
    }
    fn then(self, m: M3, t: V3) -> Self {
        // self * [m | t]
        let t2 = mv(&self.m, t);
        Pose { m: mm(&self.m, &m), t: [self.t[0] + t2[0], self.t[1] + t2[1], self.t[2] + t2[2]] }
    }
    pub fn tr(self, x: f32, y: f32, z: f32) -> Self {
        self.then(I3, [x, y, z])
    }
    pub fn sc(self, x: f32, y: f32, z: f32) -> Self {
        self.then([[x, 0.0, 0.0], [0.0, y, 0.0], [0.0, 0.0, z]], [0.0; 3])
    }
    pub fn rx(self, d: f32) -> Self {
        self.then(rx(d), [0.0; 3])
    }
    pub fn ry(self, d: f32) -> Self {
        self.then(ry(d), [0.0; 3])
    }
    pub fn rz(self, d: f32) -> Self {
        self.then(rz(d), [0.0; 3])
    }
    pub fn apply(&self, p: V3) -> V3 {
        let r = mv(&self.m, p);
        [r[0] + self.t[0], r[1] + self.t[1], r[2] + self.t[2]]
    }
}

/// `CubeListBuilder.texOffs(u, v).addBox(x, y, z, w, h, d, inflate)` inside a part with
/// `PartPose.offsetAndRotation(offset, rot)` (rotation in degrees, applied Z·Y·X like the game).
#[derive(Clone, Copy)]
pub struct Cube {
    pub uv: [f32; 2],
    pub from: V3,
    pub size: V3,
    pub inflate: f32,
    pub offset: V3,
    pub rot: V3,
}

fn cube(u: f32, v: f32, from: V3, size: V3, offset: V3) -> Cube {
    Cube { uv: [u, v], from, size, inflate: 0.0, offset, rot: [0.0; 3] }
}

pub struct Part {
    pub layers: Vec<Layer>,
    pub tex_size: [f32; 2],
    pub cubes: Vec<Cube>,
    pub pose: Pose,
}

/// Faces of a part in block-local coordinates (0..1) with USD st coordinates.
pub fn part_quads(p: &Part) -> Vec<([V3; 4], [[f32; 2]; 4])> {
    let mut out = Vec::new();
    let [tw, th] = p.tex_size;
    for c in &p.cubes {
        let (w, h, d) = (c.size[0], c.size[1], c.size[2]);
        let i = c.inflate;
        let (x0, y0, z0) = (c.from[0] - i, c.from[1] - i, c.from[2] - i);
        let (x1, y1, z1) = (c.from[0] + w + i, c.from[1] + h + i, c.from[2] + d + i);
        let v1 = [x0, y0, z0];
        let v2 = [x1, y0, z0];
        let v3 = [x1, y1, z0];
        let v4 = [x0, y1, z0];
        let v5 = [x0, y0, z1];
        let v6 = [x1, y0, z1];
        let v7 = [x1, y1, z1];
        let v8 = [x0, y1, z1];
        let [u, v] = c.uv;
        let (u0, u1, u2, u3, u4, u5) = (u, u + d, u + d + w, u + d + w + w, u + d + w + d, u + d + w + d + w);
        let (va, vb, vc) = (v, v + d, v + d + h);
        // ModelPart.Cube polygons: vertices + (uA, vA, uB, vB)
        let faces: [([V3; 4], [f32; 4]); 6] = [
            ([v6, v5, v1, v2], [u1, va, u2, vb]), // down
            ([v3, v4, v8, v7], [u2, vb, u3, va]), // up
            ([v1, v5, v8, v4], [u0, vb, u1, vc]), // west
            ([v2, v1, v4, v3], [u1, vb, u2, vc]), // north
            ([v6, v2, v3, v7], [u2, vb, u4, vc]), // east
            ([v5, v6, v7, v8], [u4, vb, u5, vc]), // south
        ];
        // part pose: offset + rotation (Z * Y * X), then px -> blocks, then renderer pose
        let r = mm(&mm(&rz(c.rot[2]), &ry(c.rot[1])), &rx(c.rot[0]));
        let xf = |q: V3| -> V3 {
            let a = mv(&r, q);
            p.pose.apply([(a[0] + c.offset[0]) / 16.0, (a[1] + c.offset[1]) / 16.0, (a[2] + c.offset[2]) / 16.0])
        };
        let center = xf([(x0 + x1) / 2.0, (y0 + y1) / 2.0, (z0 + z1) / 2.0]);
        for (verts, [ua, vva, ub, vvb]) in faces {
            let pos = verts.map(xf);
            // Polygon: vertex 0 -> (uB, vA), 1 -> (uA, vA), 2 -> (uA, vB), 3 -> (uB, vB)
            let px = [[ub, vva], [ua, vva], [ua, vvb], [ub, vvb]];
            let st = px.map(|[uu, vv]| [uu / tw, 1.0 - vv / th]);
            let e1 = [pos[1][0] - pos[0][0], pos[1][1] - pos[0][1], pos[1][2] - pos[0][2]];
            let e2 = [pos[3][0] - pos[0][0], pos[3][1] - pos[0][1], pos[3][2] - pos[0][2]];
            let n = [e1[1] * e2[2] - e1[2] * e2[1], e1[2] * e2[0] - e1[0] * e2[2], e1[0] * e2[1] - e1[1] * e2[0]];
            if n.iter().map(|v| v * v).sum::<f32>() < 1e-12 {
                continue; // zero-size face
            }
            let fc = [0, 1, 2].map(|k| pos.iter().map(|p| p[k]).sum::<f32>() / 4.0);
            let out_dir = [fc[0] - center[0], fc[1] - center[1], fc[2] - center[2]];
            if n[0] * out_dir[0] + n[1] * out_dir[1] + n[2] * out_dir[2] < 0.0 {
                out.push(([pos[0], pos[3], pos[2], pos[1]], [st[0], st[3], st[2], st[1]]));
            } else {
                out.push((pos, st));
            }
        }
    }
    out
}

fn tex(path: &str) -> Vec<Layer> {
    vec![Layer { tex: format!("minecraft:entity/{path}"), tint: None }]
}

/// The game's Direction.toYRot(): south 0, west 90, north 180, east 270.
fn y_rot(facing: &str) -> f32 {
    match facing {
        "west" => 90.0,
        "north" => 180.0,
        "east" => 270.0,
        _ => 0.0,
    }
}

const WOODS: &[&str] = &["dark_oak", "pale_oak", "oak", "spruce", "birch", "jungle", "acacia", "mangrove", "cherry", "bamboo", "crimson", "warped", "poplar"];
const COLORS: &[(&str, u32)] = &[
    ("light_blue", 0x3AB3DA),
    ("light_gray", 0x9D9D97),
    ("white", 0xF9FFFE),
    ("orange", 0xF9801D),
    ("magenta", 0xC74EBD),
    ("yellow", 0xFED83D),
    ("lime", 0x80C71F),
    ("pink", 0xF38BAA),
    ("gray", 0x474F52),
    ("cyan", 0x169C9C),
    ("purple", 0x8932B8),
    ("blue", 0x3C44AA),
    ("brown", 0x835432),
    ("green", 0x5E7C16),
    ("red", 0xB02E26),
    ("black", 0x1D1D21),
];

pub fn color_prefix(n: &str) -> Option<(&'static str, u32)> {
    COLORS.iter().find(|(c, _)| n.starts_with(&format!("{c}_"))).copied()
}

fn banner_pose(s: &BlockState) -> Pose {
    let k = 2.0 / 3.0;
    let face = |f: &str| y_rot(f);
    if s.short_name().ends_with("_wall_banner") {
        Pose::id().tr(0.5, -0.16666667, 0.5).ry(-face(s.prop("facing").unwrap_or("south"))).tr(0.0, -0.3125, -0.4375).sc(k, -k, -k)
    } else {
        Pose::id().tr(0.5, 0.5, 0.5).ry(-s.prop("rotation").and_then(|r| r.parse::<f32>().ok()).unwrap_or(0.0) * 22.5).sc(k, -k, -k)
    }
}

/// The banner flag cloth (layers are filled in from NBT by bentity.rs).
pub fn banner_flag_part(s: &BlockState) -> Option<Part> {
    if !s.short_name().ends_with("_banner") {
        return None;
    }
    Some(Part { layers: vec![], tex_size: [64.0, 64.0], cubes: vec![cube(0.0, 0.0, [-10.0, 0.0, -2.0], [20.0, 40.0, 1.0], [0.0, -32.0, 0.0])], pose: banner_pose(s) })
}

/// Geometry for block-entity blocks. None if the block is not handled.
pub fn geometry(s: &BlockState) -> Option<Vec<Part>> {
    let n = s.short_name();
    let n = n.strip_prefix("waxed_").unwrap_or(n);
    let prop = |k: &str| s.prop(k).unwrap_or("");
    let center = Pose::id().tr(0.5, 0.5, 0.5);

    // ---- chests (ChestRenderer / ChestModel) ----
    let chest_tex = match n {
        "chest" => Some("normal"),
        "trapped_chest" => Some("trapped"),
        "ender_chest" => Some("ender"),
        "copper_chest" => Some("copper"),
        "exposed_copper_chest" => Some("copper_exposed"),
        "weathered_copper_chest" => Some("copper_weathered"),
        "oxidized_copper_chest" => Some("copper_oxidized"),
        _ => None,
    };
    if let Some(t) = chest_tex {
        let pose = center.ry(-y_rot(prop("facing"))).tr(-0.5, -0.5, -0.5);
        let (suffix, cubes) = match prop("type") {
            // LEFT half: partner is clockwise of facing, so this half is open towards local -x.
            "left" => (
                "_left",
                vec![
                    cube(0.0, 19.0, [0.0, 0.0, 1.0], [15.0, 10.0, 14.0], [0.0; 3]),
                    cube(0.0, 0.0, [0.0, 0.0, 0.0], [15.0, 5.0, 14.0], [0.0, 9.0, 1.0]),
                    cube(0.0, 0.0, [0.0, -2.0, 14.0], [1.0, 4.0, 1.0], [0.0, 8.0, 1.0]),
                ],
            ),
            "right" => (
                "_right",
                vec![
                    cube(0.0, 19.0, [1.0, 0.0, 1.0], [15.0, 10.0, 14.0], [0.0; 3]),
                    cube(0.0, 0.0, [1.0, 0.0, 0.0], [15.0, 5.0, 14.0], [0.0, 9.0, 1.0]),
                    cube(0.0, 0.0, [15.0, -2.0, 14.0], [1.0, 4.0, 1.0], [0.0, 8.0, 1.0]),
                ],
            ),
            _ => (
                "",
                vec![
                    cube(0.0, 19.0, [1.0, 0.0, 1.0], [14.0, 10.0, 14.0], [0.0; 3]),
                    cube(0.0, 0.0, [1.0, 0.0, 0.0], [14.0, 5.0, 14.0], [0.0, 9.0, 1.0]),
                    cube(0.0, 0.0, [7.0, -2.0, 14.0], [2.0, 4.0, 1.0], [0.0, 8.0, 1.0]),
                ],
            ),
        };
        let suffix = if t == "ender" { "" } else { suffix };
        return Some(vec![Part { layers: tex(&format!("chest/{t}{suffix}")), tex_size: [64.0, 64.0], cubes, pose }]);
    }

    // ---- hanging signs (HangingSignRenderer, <26.3 entity renderer fallback) ----
    if let Some(wood) = n.strip_suffix("_wall_hanging_sign").or_else(|| n.strip_suffix("_hanging_sign")).filter(|w| WOODS.contains(w)) {
        let wall = n.ends_with("_wall_hanging_sign");
        let rot = if wall { y_rot(prop("facing")) } else { prop("rotation").parse::<f32>().unwrap_or(0.0) * 22.5 };
        let pose = Pose::id().tr(0.5, 0.0, 0.5).ry(-rot);
        let mut cubes = vec![cube(0.0, 12.0, [-7.0, 0.0, -1.0], [14.0, 10.0, 2.0], [0.0; 3])];
        if wall {
            cubes.push(cube(0.0, 0.0, [-8.0, 14.0, -2.0], [16.0, 2.0, 4.0], [0.0; 3]));
            cubes.push(cube(0.0, 6.0, [-5.5, 10.0, -0.5], [1.0, 4.0, 1.0], [0.0; 3]));
            cubes.push(cube(0.0, 6.0, [4.5, 10.0, -0.5], [1.0, 4.0, 1.0], [0.0; 3]));
        } else if prop("attached") == "true" {
            let mut left = cube(14.0, 6.0, [-0.5, 0.0, -0.5], [1.0, 6.5, 1.0], [-4.5, 10.0, 0.0]);
            left.rot = [0.0, 0.0, -32.0];
            let mut right = cube(14.0, 6.0, [-0.5, 0.0, -0.5], [1.0, 6.5, 1.0], [4.5, 10.0, 0.0]);
            right.rot = [0.0, 0.0, 32.0];
            cubes.push(left);
            cubes.push(right);
        } else {
            cubes.push(cube(0.0, 6.0, [-5.5, 10.0, -0.5], [1.0, 6.0, 1.0], [0.0; 3]));
            cubes.push(cube(0.0, 6.0, [4.5, 10.0, -0.5], [1.0, 6.0, 1.0], [0.0; 3]));
        }
        return Some(vec![Part { layers: tex(&format!("signs/hanging/{wood}")), tex_size: [64.0, 32.0], cubes, pose }]);
    }

    // ---- signs (SignRenderer) ----
    if let Some(wood) = n.strip_suffix("_wall_sign").or_else(|| n.strip_suffix("_sign")).filter(|w| WOODS.contains(w)) {
        let wall = n.ends_with("_wall_sign");
        let rot = if wall { y_rot(prop("facing")) } else { prop("rotation").parse::<f32>().unwrap_or(0.0) * 22.5 };
        let k = 2.0 / 3.0;
        let mut pose = Pose::id().tr(0.5, 0.75 * k, 0.5).ry(-rot);
        if wall {
            pose = pose.tr(0.0, -0.3125, -0.4375);
        }
        let pose = pose.sc(k, -k, -k);
        let mut cubes = vec![cube(0.0, 0.0, [-12.0, -14.0, -1.0], [24.0, 12.0, 2.0], [0.0; 3])];
        if !wall {
            cubes.push(cube(0.0, 14.0, [-1.0, -2.0, -1.0], [2.0, 14.0, 2.0], [0.0; 3]));
        }
        return Some(vec![Part { layers: tex(&format!("signs/{wood}")), tex_size: [64.0, 32.0], cubes, pose }]);
    }

    // ---- beds (BedRenderer) ----
    if let Some(color) = n.strip_suffix("_bed").filter(|c| COLORS.iter().any(|(x, _)| x == c)) {
        let pose = Pose::id().tr(0.0, 0.5625, 0.0).rx(90.0).tr(0.5, 0.5, 0.5).rz(180.0 + y_rot(prop("facing"))).tr(-0.5, -0.5, -0.5);
        let leg = |u: f32, v: f32, from: V3, rot: V3| Cube { uv: [u, v], from, size: [3.0, 3.0, 3.0], inflate: 0.0, offset: [0.0; 3], rot };
        let cubes = if prop("part") == "head" {
            vec![cube(0.0, 0.0, [0.0; 3], [16.0, 16.0, 6.0], [0.0; 3]), leg(50.0, 6.0, [0.0, 6.0, 0.0], [90.0, 0.0, 90.0]), leg(50.0, 18.0, [-16.0, 6.0, 0.0], [90.0, 0.0, 180.0])]
        } else {
            vec![
                cube(0.0, 22.0, [0.0; 3], [16.0, 16.0, 6.0], [0.0; 3]),
                leg(50.0, 0.0, [0.0, 6.0, -16.0], [90.0, 0.0, 0.0]),
                leg(50.0, 12.0, [-16.0, 6.0, -16.0], [90.0, 0.0, 270.0]),
            ]
        };
        return Some(vec![Part { layers: tex(&format!("bed/{color}")), tex_size: [64.0, 64.0], cubes, pose }]);
    }

    // ---- shulker boxes (ShulkerBoxRenderer) ----
    if n == "shulker_box" || n.ends_with("_shulker_box") {
        let t = match n.strip_suffix("_shulker_box") {
            Some(c) => format!("shulker/shulker_{c}"),
            None => "shulker/shulker".to_string(),
        };
        let mut pose = center.sc(0.9995, 0.9995, 0.9995);
        pose = match prop("facing") {
            "down" => pose.rx(180.0),
            "north" => pose.rx(90.0).rz(180.0),
            "south" => pose.rx(90.0),
            "west" => pose.rx(90.0).rz(90.0),
            "east" => pose.rx(90.0).rz(-90.0),
            _ => pose,
        };
        let pose = pose.sc(1.0, -1.0, -1.0).tr(0.0, -1.0, 0.0);
        // The lid is inflated by a hair so its sides don't z-fight with the base where they overlap.
        let mut lid = cube(0.0, 0.0, [-8.0, -16.0, -8.0], [16.0, 12.0, 16.0], [0.0, 24.0, 0.0]);
        lid.inflate = 0.01;
        let cubes = vec![cube(0.0, 28.0, [-8.0, -8.0, -8.0], [16.0, 8.0, 16.0], [0.0, 24.0, 0.0]), lid];
        return Some(vec![Part { layers: tex(&t), tex_size: [64.0, 64.0], cubes, pose }]);
    }

    // ---- heads (SkullBlockRenderer) ----
    let skull = [
        ("player", "player/wide/steve", 64.0, true),
        ("zombie", "zombie/zombie", 64.0, true),
        ("skeleton", "skeleton/skeleton", 32.0, false),
        ("wither_skeleton", "skeleton/wither_skeleton", 32.0, false),
        ("creeper", "creeper/creeper", 32.0, false),
    ];
    for (kind, t, th, hat) in skull {
        let standing = [format!("{kind}_head"), format!("{kind}_skull")];
        let wall = [format!("{kind}_wall_head"), format!("{kind}_wall_skull")];
        let is_wall = wall.iter().any(|w| w == n);
        if !(is_wall || standing.iter().any(|w| w == n)) {
            continue;
        }
        // World-space yaw so the face (model -Z) points where the block faces.
        let (base, yaw) = if is_wall {
            let f = prop("facing");
            let (sx, sz) = match f {
                "north" => (0.0, -1.0),
                "south" => (0.0, 1.0),
                "west" => (-1.0, 0.0),
                _ => (1.0, 0.0),
            };
            let yaw = match f {
                "south" => 180.0,
                "west" => 90.0,
                "east" => -90.0,
                _ => 0.0,
            };
            (Pose::id().tr(0.5 - sx * 0.25, 0.25, 0.5 - sz * 0.25), yaw)
        } else {
            (Pose::id().tr(0.5, 0.0, 0.5), 180.0 - prop("rotation").parse::<f32>().unwrap_or(0.0) * 22.5)
        };
        let pose = base.ry(yaw).sc(-1.0, -1.0, 1.0);
        let mut cubes = vec![cube(0.0, 0.0, [-4.0, -8.0, -4.0], [8.0, 8.0, 8.0], [0.0; 3])];
        if hat {
            let mut h = cube(32.0, 0.0, [-4.0, -8.0, -4.0], [8.0, 8.0, 8.0], [0.0; 3]);
            h.inflate = 0.25;
            cubes.push(h);
        }
        return Some(vec![Part { layers: tex(t), tex_size: [64.0, th], cubes, pose }]);
    }

    // ---- banners (BannerRenderer): pole and bar; the flag depends on NBT (bentity.rs) ----
    if n.ends_with("_banner") {
        color_prefix(n)?;
        let pose = banner_pose(s);
        let mut sticks = vec![cube(0.0, 42.0, [-10.0, -32.0, -1.0], [20.0, 2.0, 2.0], [0.0; 3])];
        if !n.ends_with("_wall_banner") {
            sticks.push(cube(44.0, 0.0, [-1.0, -30.0, -1.0], [2.0, 42.0, 2.0], [0.0; 3]));
        }
        return Some(vec![Part { layers: vec![Layer { tex: "minecraft:entity/banner/banner_base".into(), tint: None }], tex_size: [64.0, 64.0], cubes: sticks, pose }]);
    }

    // ---- decorated pots (DecoratedPotRenderer) ----
    if n == "decorated_pot" {
        let pose = center.ry(-y_rot(prop("facing"))).tr(-0.5, -0.5, -0.5);
        let base_cubes = vec![
            cube(0.0, 0.0, [4.0, 17.0, 4.0], [8.0, 3.0, 8.0], [0.0; 3]),    // neck
            cube(0.0, 13.0, [5.0, 16.0, 5.0], [6.0, 1.0, 6.0], [0.0; 3]),   // collar
            cube(0.0, 13.0, [1.0, 0.0, 1.0], [14.0, 0.5, 14.0], [0.0; 3]),  // bottom cap
            cube(0.0, 13.0, [1.0, 15.5, 1.0], [14.0, 0.5, 14.0], [0.0; 3]), // top cap
        ];
        let body_cubes = vec![cube(0.0, 0.0, [1.0, 0.0, 1.0], [14.0, 16.0, 14.0], [0.0; 3])];
        return Some(vec![
            Part { layers: tex("decorated_pot/decorated_pot_base"), tex_size: [32.0, 32.0], cubes: base_cubes, pose },
            Part { layers: tex("decorated_pot/decorated_pot_side"), tex_size: [16.0, 16.0], cubes: body_cubes, pose },
        ]);
    }

    // ---- conduits (ConduitRenderer) ----
    if n == "conduit" {
        return Some(vec![
            Part { layers: tex("conduit/cage"), tex_size: [32.0, 16.0], cubes: vec![cube(0.0, 0.0, [-4.0, -4.0, -4.0], [8.0, 8.0, 8.0], [0.0; 3])], pose: center },
            Part { layers: tex("conduit/base"), tex_size: [32.0, 16.0], cubes: vec![cube(0.0, 0.0, [-3.0, -3.0, -3.0], [6.0, 6.0, 6.0], [0.0; 3])], pose: center },
        ]);
    }

    None
}

fn open_book_part(pose: Pose) -> Part {
    let spine = cube(12.0, 0.0, [-0.5, -5.0, -0.5], [1.0, 10.0, 1.0], [0.0; 3]);
    let mut left_cover = cube(0.0, 0.0, [-6.0, -5.0, -0.5], [6.0, 10.0, 1.0], [0.0; 3]);
    left_cover.rot = [0.0, -65.0, 0.0];
    let mut right_cover = cube(16.0, 0.0, [0.0, -5.0, -0.5], [6.0, 10.0, 1.0], [0.0; 3]);
    right_cover.rot = [0.0, 65.0, 0.0];
    let mut left_pages = cube(0.0, 10.0, [-5.0, -4.0, 0.5], [5.0, 8.0, 1.0], [0.0; 3]);
    left_pages.rot = [0.0, -60.0, 0.0];
    let mut right_pages = cube(12.0, 10.0, [0.0, -4.0, 0.5], [5.0, 8.0, 1.0], [0.0; 3]);
    right_pages.rot = [0.0, 60.0, 0.0];
    Part { layers: tex("enchantment/enchanting_table_book"), tex_size: [64.0, 32.0], cubes: vec![spine, left_cover, right_cover, left_pages, right_pages], pose }
}

/// Entity attachments for blocks that already have JSON frame/stand geometry (bells, lectern & enchanting books).
pub fn attachment_geometry(s: &BlockState) -> Option<Vec<Part>> {
    let n = s.short_name();
    let prop = |k: &str| s.prop(k).unwrap_or("");
    match n {
        "bell" => {
            let yaw = y_rot(prop("facing"));
            let pose = Pose::id().tr(0.5, 13.0 / 16.0, 0.5).ry(-yaw);
            let cubes = vec![cube(0.0, 0.0, [-3.0, -7.0, -3.0], [6.0, 7.0, 6.0], [0.0; 3]), cube(0.0, 13.0, [-4.0, -9.0, -4.0], [8.0, 2.0, 8.0], [0.0; 3])];
            Some(vec![Part { layers: tex("bell/bell_body"), tex_size: [32.0, 32.0], cubes, pose }])
        }
        "enchanting_table" => {
            let pose = Pose::id().tr(0.5, 1.05, 0.5).rx(-60.0);
            Some(vec![open_book_part(pose)])
        }
        "lectern" if prop("has_book") == "true" => {
            let pose = Pose::id().tr(0.5, 0.92, 0.5).ry(-y_rot(prop("facing"))).rx(-67.5);
            Some(vec![open_book_part(pose)])
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(n: &str, p: &[(&str, &str)]) -> BlockState {
        BlockState { name: format!("minecraft:{n}"), props: p.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect() }
    }
    fn bounds(parts: &[Part]) -> (V3, V3) {
        let mut lo = [f32::MAX; 3];
        let mut hi = [f32::MIN; 3];
        for p in parts {
            for (pos, _) in part_quads(p) {
                for v in pos {
                    for i in 0..3 {
                        lo[i] = lo[i].min(v[i]);
                        hi[i] = hi[i].max(v[i]);
                    }
                }
            }
        }
        (lo, hi)
    }
    fn close(a: V3, b: V3) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-3)
    }

    #[test]
    fn chest_bounds_and_lock_side() {
        let g = geometry(&st("chest", &[("facing", "north"), ("type", "single")])).unwrap();
        let (lo, hi) = bounds(&g);
        assert!(close(lo, [1.0 / 16.0, 0.0, 0.0]) && close(hi, [15.0 / 16.0, 14.0 / 16.0, 15.0 / 16.0]), "{lo:?} {hi:?}");
        // lock sticks out on the north side (z < 1/16)
        let g = geometry(&st("chest", &[("facing", "east"), ("type", "single")])).unwrap();
        let (_, hi) = bounds(&g);
        assert!(hi[0] > 15.5 / 16.0, "lock must face east: {hi:?}");
    }

    #[test]
    fn double_chest_halves_meet() {
        // facing south: LEFT half's partner is west, so LEFT spans to x=0.
        let l = geometry(&st("chest", &[("facing", "south"), ("type", "left")])).unwrap();
        let r = geometry(&st("chest", &[("facing", "south"), ("type", "right")])).unwrap();
        assert!(bounds(&l).0[0].abs() < 1e-3);
        assert!((bounds(&r).1[0] - 1.0).abs() < 1e-3);
    }

    #[test]
    fn sign_sizes() {
        let g = geometry(&st("oak_sign", &[("rotation", "0")])).unwrap();
        let (lo, hi) = bounds(&g);
        assert!(close(lo, [0.0, 0.0, 7.0 / 16.0 + 1.0 / 3.0 / 16.0]) || lo[1].abs() < 1e-3, "{lo:?}");
        assert!((hi[1] - 17.333 / 16.0).abs() < 1e-3, "standing sign top {hi:?}");
        assert!((hi[0] - lo[0] - 1.0).abs() < 1e-3, "board 1 block wide");
        let w = geometry(&st("spruce_wall_sign", &[("facing", "south")])).unwrap();
        let (lo, hi) = bounds(&w);
        assert!(lo[2] < 0.15 && hi[2] < 0.15, "wall sign hugs the north wall when facing south: {lo:?} {hi:?}");
        assert!((hi[1] - lo[1] - 0.5).abs() < 1e-3, "board 8px tall");
    }

    #[test]
    fn bed_shulker_head_banner() {
        let (lo, hi) = bounds(&geometry(&st("white_bed", &[("facing", "north"), ("part", "head"), ("occupied", "false")])).unwrap());
        assert!((hi[1] - 9.0 / 16.0).abs() < 1e-3 && lo[1].abs() < 1e-3, "bed 9px tall incl. legs: {lo:?} {hi:?}");
        let (lo, hi) = bounds(&geometry(&st("white_shulker_box", &[("facing", "up")])).unwrap());
        assert!(lo[1].abs() < 1e-2 && (hi[1] - 1.0).abs() < 1e-2, "{lo:?} {hi:?}");
        let (lo, hi) = bounds(&geometry(&st("player_head", &[("rotation", "0")])).unwrap());
        assert!((hi[1] - 8.25 / 16.0).abs() < 1e-3 && (lo[0] - 3.75 / 16.0).abs() < 1e-3, "{lo:?} {hi:?}");
        let (lo, hi) = bounds(&geometry(&st("white_banner", &[("rotation", "0")])).unwrap());
        assert!(lo[1] > -0.01 && hi[1] > 1.7 && hi[1] < 1.9, "standing banner pole+bar ~1.8 blocks: {lo:?} {hi:?}");
        let flag = banner_flag_part(&st("white_banner", &[("rotation", "0")])).unwrap();
        assert_eq!(part_quads(&flag).len(), 6);
        assert!(geometry(&st("stone", &[])).is_none());
    }

    #[test]
    fn hanging_sign_pot_conduit_bell_and_books() {
        let hs = geometry(&st("oak_hanging_sign", &[("rotation", "0"), ("attached", "false")])).unwrap();
        let (lo, hi) = bounds(&hs);
        assert!(lo[1] >= -1e-3 && (hi[1] - 1.0).abs() < 1e-3, "ceiling hanging sign reaches y=1: {lo:?} {hi:?}");
        let whs = geometry(&st("spruce_wall_hanging_sign", &[("facing", "north")])).unwrap();
        let (lo, hi) = bounds(&whs);
        assert!((hi[0] - lo[0] - 1.0).abs() < 1e-3 && (hi[1] - 1.0).abs() < 1e-3, "wall hanging sign bar spans 16px: {lo:?} {hi:?}");

        let pot = geometry(&st("decorated_pot", &[("facing", "south")])).unwrap();
        let (lo, hi) = bounds(&pot);
        assert!(lo[0] > 0.05 && hi[0] < 0.95 && hi[1] > 1.2, "decorated pot neck > 1 block: {lo:?} {hi:?}");

        let cond = geometry(&st("conduit", &[])).unwrap();
        let (lo, hi) = bounds(&cond);
        assert!(close(lo, [0.25; 3]) && close(hi, [0.75; 3]), "conduit 8px centered cage: {lo:?} {hi:?}");

        let bell = attachment_geometry(&st("bell", &[("facing", "north"), ("attachment", "ceiling")])).unwrap();
        assert!(!bounds(&bell).0[0].is_nan());

        let enc = attachment_geometry(&st("enchanting_table", &[])).unwrap();
        assert!(bounds(&enc).1[1] > 0.9, "floating enchanting book sits above table");
        assert!(attachment_geometry(&st("lectern", &[("facing", "north"), ("has_book", "false")])).is_none());
        assert!(attachment_geometry(&st("lectern", &[("facing", "north"), ("has_book", "true")])).is_some());
    }
}
