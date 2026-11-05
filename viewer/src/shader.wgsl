struct Globals {
    viewproj: mat4x4<f32>,   // camera-relative (no translation)
    sun: vec4<f32>,          // xyz direction to the sun, w ambient
    fog: vec4<f32>,          // rgb colour, w density (1/blocks)
    params: vec4<f32>,       // x pages, y debug mode, z sun strength, w emission scale
};

struct Mat {
    a: vec4<f32>,            // kind, emit (-1 = self-lit albedo), has emission texture, 0
    color: vec4<f32>,
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var atlas: texture_2d_array<f32>;
@group(0) @binding(2) var<storage, read> mats: array<Mat>;

struct PC {
    origin: vec4<f32>,       // node origin relative to the camera, w = 1 / quantisation scale
    info: vec4<f32>,         // x level
};
var<push_constant> pc: PC;

struct VIn {
    @location(0) p: vec4<u32>,     // quantised xyz + material id
    @location(1) n: vec4<f32>,
    @location(2) uv: vec2<f32>,
};

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) mat: u32,
    @location(2) n: vec3<f32>,
    @location(3) rel: vec3<f32>,
};

@vertex
fn vs(v: VIn) -> VOut {
    var o: VOut;
    let rel = pc.origin.xyz + vec3<f32>(v.p.xyz) * pc.origin.w;
    o.pos = g.viewproj * vec4<f32>(rel, 1.0);
    o.uv = v.uv;
    o.mat = v.p.w;
    o.n = v.n.xyz;
    o.rel = rel;
    return o;
}

const TILE: u32 = 16u;
const PER_ROW: u32 = 64u;

struct Texel {
    albedo: vec4<f32>,
    coord: vec2<i32>,
    page: u32,
    lvl: i32,
};

fn fetch(uv: vec2<f32>, id: u32) -> Texel {
    // manual mip selection from the continuous UVs (greedy faces repeat the texture per block)
    let du = dpdx(uv) * f32(TILE);
    let dv = dpdy(uv) * f32(TILE);
    let rho = max(dot(du, du), dot(dv, dv));
    let lod = clamp(0.5 * log2(max(rho, 1e-8)), 0.0, 4.0);
    let lvl = u32(lod + 0.5);
    let ts = TILE >> lvl;
    var t = fract(uv);
    t.y = 1.0 - t.y;
    let slot = id % (PER_ROW * PER_ROW);
    let page = id / (PER_ROW * PER_ROW);
    let origin = vec2<u32>(slot % PER_ROW, slot / PER_ROW) * ts;
    let texel = origin + min(vec2<u32>(t * f32(ts)), vec2<u32>(ts - 1u));
    var r: Texel;
    r.coord = vec2<i32>(texel);
    r.page = page;
    r.lvl = i32(lvl);
    r.albedo = textureLoad(atlas, r.coord, i32(page), r.lvl);
    return r;
}

fn shade(i: VOut, t: Texel) -> vec3<f32> {
    let m = mats[i.mat];
    let n = normalize(i.n);
    let ndl = max(dot(n, g.sun.xyz), 0.0);
    // a little directional variation so flat-lit sides stay readable
    let side = 0.9 + 0.1 * abs(n.x) - 0.05 * abs(n.z);
    var c = t.albedo.rgb * (g.sun.w * side + g.params.z * ndl);
    if (m.a.y < 0.0) {
        c = max(c, t.albedo.rgb);
    } else if (m.a.y > 0.0 && m.a.z > 0.5) {
        let e = textureLoad(atlas, t.coord, i32(t.page + u32(g.params.x)), t.lvl).rgb;
        c = max(c, e * min(1.0, 0.5 + m.a.y * g.params.w));
    }
    if (g.params.y > 0.5) {
        // debug: tint by level
        let l = pc.info.x;
        let tint = vec3<f32>(fract(l * 0.37 + 0.1), fract(l * 0.61 + 0.5), fract(l * 0.17 + 0.8));
        c = mix(c, tint, 0.45);
    }
    let d = length(i.rel);
    let f = 1.0 - exp(-(d * g.fog.w) * (d * g.fog.w));
    return mix(c, g.fog.rgb, f);
}

@fragment
fn fs_opaque(i: VOut) -> @location(0) vec4<f32> {
    let t = fetch(i.uv, i.mat);
    let kind = u32(mats[i.mat].a.x);
    if ((kind == 1u || kind == 5u) && t.albedo.a < 0.5) {
        discard;
    }
    return vec4<f32>(shade(i, t), 1.0);
}

@fragment
fn fs_trans(i: VOut) -> @location(0) vec4<f32> {
    let t = fetch(i.uv, i.mat);
    let kind = u32(mats[i.mat].a.x);
    var a = t.albedo.a;
    if (kind == 3u) {
        a = max(a, 0.72);
    }
    if (a < 0.02) {
        discard;
    }
    return vec4<f32>(shade(i, t), a);
}

// ---- overlay: frame-time graph (screen-space rectangles) ----
struct OIn {
    @location(0) p: vec2<f32>,
    @location(1) c: vec4<f32>,
};
struct OOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) c: vec4<f32>,
};
@vertex
fn vs_overlay(v: OIn) -> OOut {
    var o: OOut;
    o.pos = vec4<f32>(v.p, 0.0, 1.0);
    o.c = v.c;
    return o;
}
@fragment
fn fs_overlay(i: OOut) -> @location(0) vec4<f32> {
    return i.c;
}
