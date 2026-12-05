// Dürer viewer, geometry passes: opaque G-buffer (direct light + ambient term), sun shadow maps,
// weighted-blended order-independent transparency (glass, water), LOD cross-fade by dithering.
// Shared helpers (Globals, sky, fog) are prepended from common.wgsl.

struct Mat {
    a: vec4<f32>,            // kind, emit (-1 = self-lit albedo), has emission texture, 0
    color: vec4<f32>,
};

@group(0) @binding(1) var atlas: texture_2d_array<f32>;
@group(0) @binding(2) var<storage, read> mats: array<Mat>;
@group(0) @binding(3) var atlas_pbr: texture_2d_array<f32>;

struct PC {
    origin: vec4<f32>,       // node origin relative to the camera, w = 1 / quantisation scale
    info: vec4<f32>,         // x level, y fade (+v: fading in / visible, -v: fading out), z cascade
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

@vertex
fn vs_shadow(v: VIn) -> VOut {
    var o: VOut;
    let rel = pc.origin.xyz + vec3<f32>(v.p.xyz) * pc.origin.w;
    o.pos = g.shadow[u32(pc.info.z)] * vec4<f32>(rel, 1.0);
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

fn fetch_with_derivs(uv: vec2<f32>, id: u32, duv1: vec2<f32>, duv2: vec2<f32>) -> Texel {
    // manual mip selection from the continuous UVs (greedy faces repeat the texture per block)
    let du = duv1 * f32(TILE);
    let dv = duv2 * f32(TILE);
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

struct PbrTexel {
    tn: vec3<f32>,
    ao: f32,
    roughness: f32,
    metallic: f32,
};

fn fetch_pbr(t: Texel) -> PbrTexel {
    var r: PbrTexel;
    if (g.fog.z < 0.5) {
        let na = textureLoad(atlas_pbr, vec2<i32>(0, 0), 0, 0);
        let orm = textureLoad(atlas_pbr, vec2<i32>(0, 0), 1, 0);
        r.tn = vec3<f32>(0.0, 0.0, 1.0);
        r.ao = min(na.a, orm.r);
        r.roughness = clamp(orm.g, 0.04, 1.0);
        r.metallic = clamp(orm.b, 0.0, 1.0);
        return r;
    }
    let na = textureLoad(atlas_pbr, t.coord, i32(t.page), t.lvl);
    let orm = textureLoad(atlas_pbr, t.coord, i32(t.page + u32(g.fog.z)), t.lvl);
    var tn = na.xyz * 2.0 - 1.0;
    if (dot(tn, tn) < 0.01) {
        tn = vec3<f32>(0.0, 0.0, 1.0);
    } else {
        tn = normalize(tn);
    }
    r.tn = tn;
    r.ao = min(na.a, orm.r);
    r.roughness = clamp(orm.g, 0.04, 1.0);
    r.metallic = clamp(orm.b, 0.0, 1.0);
    return r;
}

fn tangent_frame(n: vec3<f32>, dp1: vec3<f32>, dp2: vec3<f32>, duv1: vec2<f32>, duv2: vec2<f32>) -> mat3x3<f32> {
    let det = duv1.x * duv2.y - duv1.y * duv2.x;
    if (abs(det) > 1e-12) {
        let inv_det = 1.0 / det;
        var t = (dp1 * duv2.y - dp2 * duv1.y) * inv_det;
        var b = (dp2 * duv1.x - dp1 * duv2.x) * inv_det;
        t = t - n * dot(n, t);
        b = b - n * dot(n, b);
        let t2 = dot(t, t);
        let b2 = dot(b, b);
        if (t2 > 1e-10 && b2 > 1e-10) {
            return mat3x3<f32>(t * inverseSqrt(t2), b * inverseSqrt(b2), n);
        }
    }
    let up = select(vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(0.0, 0.0, -1.0), abs(n.y) > 0.9);
    let ft = normalize(cross(up, n));
    let fb = cross(n, ft);
    return mat3x3<f32>(ft, fb, n);
}

// LOD cross-fade: a node fading in keeps the pixels with noise < v, the node it replaces (fading
// out with the same v) keeps the others, so every pixel shows exactly one level.
fn fade_keep(p: vec2<f32>) -> bool {
    let f = pc.info.y;
    let n = ign(p);
    if (f >= 0.0) {
        return n < f;
    }
    return n >= 1.0 + f;
}

fn debug_tint(c: vec3<f32>) -> vec3<f32> {
    if (g.params.y > 0.5) {
        let l = pc.info.x;
        let tint = vec3<f32>(fract(l * 0.37 + 0.1), fract(l * 0.61 + 0.5), fract(l * 0.17 + 0.8));
        return mix(c, tint, 0.45);
    }
    return c;
}

struct GOut {
    @location(0) albedo: vec4<f32>,  // linear albedo (sRGB target)
    @location(1) normal: vec4<f32>,  // n * 0.5 + 0.5
    @location(2) emis: vec4<f32>,    // emitted light (HDR)
    @location(3) orm: vec4<f32>,     // r: ao, g: roughness, b: metallic, a: pbr active
};

// Deferred: the G-buffer pass only fetches and alpha-tests; sun, shadows, ambient and AO are
// evaluated once per pixel in the composite (Apple GPUs lose hidden-surface removal with discard).
@fragment
fn fs_opaque(i: VOut) -> GOut {
    let duv1 = dpdx(i.uv);
    let duv2 = dpdy(i.uv);
    let dp1 = dpdx(i.rel);
    let dp2 = dpdy(i.rel);
    if (!fade_keep(i.pos.xy)) {
        discard;
    }
    let t = fetch_with_derivs(i.uv, i.mat, duv1, duv2);
    let m = mats[i.mat];
    let kind = u32(m.a.x);
    if ((kind == 1u || kind == 5u) && t.albedo.a < 0.5) {
        discard;
    }
    let albedo = debug_tint(t.albedo.rgb);
    var e = vec3<f32>(0.0);
    if (m.a.y < 0.0) {
        e = albedo * g.params.w * 1.5;
    } else if (m.a.y > 0.0 && m.a.z > 0.5) {
        e = textureLoad(atlas, t.coord, i32(t.page + u32(g.params.x)), t.lvl).rgb * min(1.0, 0.5 + m.a.y) * g.params.w;
    }
    let geom_n = normalize(i.n);
    var n = geom_n;
    var orm = vec4<f32>(1.0, 0.9, 0.0, 0.0);
    if (g.params.z > 0.5) {
        let pbr = fetch_pbr(t);
        let tbn = tangent_frame(geom_n, dp1, dp2, duv1, duv2);
        n = normalize(tbn * pbr.tn);
        orm = vec4<f32>(pbr.ao, pbr.roughness, pbr.metallic, 1.0);
    }
    var o: GOut;
    o.albedo = vec4<f32>(albedo, 1.0);
    o.normal = vec4<f32>(n * 0.5 + 0.5, 1.0);
    o.emis = vec4<f32>(e, 1.0);
    o.orm = orm;
    return o;
}

@fragment
fn fs_shadow(i: VOut) {
    let duv1 = dpdx(i.uv);
    let duv2 = dpdy(i.uv);
    // casters cross-fade like the view (complementary dither in shadow-map texels; PCF blends it)
    if (!fade_keep(i.pos.xy)) {
        discard;
    }
    let t = fetch_with_derivs(i.uv, i.mat, duv1, duv2);
    let kind = u32(mats[i.mat].a.x);
    if ((kind == 1u || kind == 5u) && t.albedo.a < 0.5) {
        discard;
    }
}

// ---- transparency: weighted blended OIT (McGuire & Bavoil 2013) ----
struct OitOut {
    @location(0) accum: vec4<f32>,
    @location(1) reveal: vec4<f32>,
};

fn water_normal(w: vec2<f32>) -> vec3<f32> {
    let t = g.cam.w;
    var dx = 0.0;
    var dz = 0.0;
    // a few travelling sine waves (gradient of the height field)
    var k = array<vec4<f32>, 4>(
        vec4<f32>(0.9, 0.4, 1.3, 0.030),
        vec4<f32>(-0.5, 1.1, 1.7, 0.022),
        vec4<f32>(1.7, -1.3, 2.3, 0.012),
        vec4<f32>(-2.9, -2.1, 3.1, 0.008),
    );
    for (var j = 0; j < 4; j++) {
        let ph = dot(k[j].xy, w) + t * k[j].z;
        let a = k[j].w * cos(ph);
        dx += a * k[j].x;
        dz += a * k[j].y;
    }
    return normalize(vec3<f32>(-dx, 1.0, -dz));
}

@fragment
fn fs_trans(i: VOut, @builtin(front_facing) front: bool) -> OitOut {
    let duv1 = dpdx(i.uv);
    let duv2 = dpdy(i.uv);
    let dp1 = dpdx(i.rel);
    let dp2 = dpdy(i.rel);
    if (!fade_keep(i.pos.xy)) {
        discard;
    }
    let t = fetch_with_derivs(i.uv, i.mat, duv1, duv2);
    let kind = u32(mats[i.mat].a.x);
    // glass and other translucent blocks: back faces culled like in Minecraft (water: both sides)
    if (kind != 3u && !front) {
        discard;
    }
    var n = normalize(i.n);
    if (!front) {
        n = -n;
    }
    var a = t.albedo.a;
    let v = normalize(i.rel);
    let albedo = debug_tint(t.albedo.rgb);
    var nn = n;
    if (kind == 3u && n.y > 0.5) {
        nn = water_normal((i.rel.xz + g.cam.xz));
    } else if (kind != 3u && g.params.z > 0.5) {
        let pbr = fetch_pbr(t);
        let tbn = tangent_frame(n, dp1, dp2, duv1, duv2);
        nn = normalize(tbn * pbr.tn);
    }
    let ndl = max(dot(nn, g.sun.xyz), 0.0);
    var sh = 1.0;
    if (ndl > 0.0) {
        sh = shadow_at(i.rel, n);
    }
    var c = albedo * (g.sun_color.rgb * g.sun_color.w * ndl * sh + ambient(nn));
    let cosv = clamp(dot(-v, nn), 0.0, 1.0);
    let fres = 0.02 + 0.98 * pow(1.0 - cosv, 5.0);
    let r = reflect(v, nn);
    var refl = sky(vec3<f32>(r.x, abs(r.y), r.z));
    let spec = pow(max(dot(r, g.sun.xyz), 0.0), 400.0) * 40.0 * sh;
    if (kind == 3u) {
        a = max(a, 0.72);
        let f = select(fres * 0.4, fres, n.y > 0.5);
        c = mix(c, refl, f) + g.sun_color.rgb * spec;
        a = mix(a, 1.0, f);
    } else {
        // glass: faint sky reflection, mostly at grazing angles
        c = c + (refl * fres + g.sun_color.rgb * spec * 0.5) * a;
        a = clamp(a + fres * 0.5, 0.0, 1.0);
    }
    if (a < 0.02) {
        discard;
    }
    c = apply_fog(c, i.rel);
    let d = length(i.rel);
    let w = clamp(a * 10.0 / (1e-5 + pow(d / 10.0, 2.0) + pow(d / 400.0, 6.0)), 1e-2, 3e3);
    var o: OitOut;
    o.accum = vec4<f32>(c * a, a) * w;
    o.reveal = vec4<f32>(a);
    return o;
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

// ---- Gaussian splats (detail blocks of the coarse levels, `--lod-splats`) ----
// One instance per splat, a 4-vertex strip spanning 3 sigma of the projected 2D Gaussian (EWA:
// Sigma2 = J Sigma3 J^T with the Jacobian of the projection at the centre, + 0.3 px low-pass).
// Lit per splat in the vertex shader like the meshes: sun from the facing weights, shadow map at
// the centre, sky/ground ambient, fog. Blended through the weighted OIT targets.

struct SIn {
    @location(0) pos: vec3<f32>,     // relative to the node origin (x0, -128, z0)
    @location(1) rot: vec4<f32>,     // quaternion w, x, y, z
    @location(2) scale: vec3<f32>,   // standard deviations along the local axes
    @location(3) col: vec4<f32>,     // unlit albedo, opacity
    @location(4) d0: vec4<f32>,      // facing weights +x, -x, +y, -y
    @location(5) d1: vec4<f32>,      // +z, -z
};

struct SOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) d: vec2<f32>,                          // offset from the centre (px, y up)
    @location(1) @interpolate(flat) conic: vec3<f32>,   // inverse 2D covariance (xx, xy, yy)
    @location(2) @interpolate(flat) color: vec4<f32>,   // lit + fogged rgb, opacity
    @location(3) @interpolate(flat) dist: f32,
};

fn quat_mat(q0: vec4<f32>) -> mat3x3<f32> {
    let q = normalize(q0);
    let w = q.x;
    let x = q.y;
    let y = q.z;
    let z = q.w;
    return mat3x3<f32>(
        vec3<f32>(1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y + w * z), 2.0 * (x * z - w * y)),
        vec3<f32>(2.0 * (x * y - w * z), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z + w * x)),
        vec3<f32>(2.0 * (x * z + w * y), 2.0 * (y * z - w * x), 1.0 - 2.0 * (x * x + y * y)),
    );
}

// Project splat `s` (camera-relative centre `rel`) with matrix `m`; `half_px` = half the target
// size in pixels. Returns the corner `corner` of its screen quad.
fn splat_project(s: SIn, rel: vec3<f32>, m: mat4x4<f32>, half_px: vec2<f32>, corner: u32, max_r: f32) -> SOut {
    var o: SOut;
    let clip = m * vec4<f32>(rel, 1.0);
    if (clip.w <= NEAR) {
        o.pos = vec4<f32>(0.0, 0.0, 0.0, 0.0);
        return o;
    }
    let r = quat_mat(s.rot);
    let sc = max(s.scale, vec3<f32>(1e-4));
    let rs = mat3x3<f32>(r[0] * sc.x, r[1] * sc.y, r[2] * sc.z);
    let cov3 = rs * transpose(rs);
    let r0 = vec3<f32>(m[0][0], m[1][0], m[2][0]);
    let r1 = vec3<f32>(m[0][1], m[1][1], m[2][1]);
    let r3 = vec3<f32>(m[0][3], m[1][3], m[2][3]);
    let w2 = clip.w * clip.w;
    let jx = (r0 * clip.w - clip.x * r3) / w2 * half_px.x;
    let jy = (r1 * clip.w - clip.y * r3) / w2 * half_px.y;
    let a = dot(jx, cov3 * jx) + 0.3;
    let b = dot(jx, cov3 * jy);
    let c = dot(jy, cov3 * jy) + 0.3;
    let det = max(a * c - b * b, 1e-12);
    o.conic = vec3<f32>(c / det, -b / det, a / det);
    // eigen axes of the 2D covariance
    let mid = 0.5 * (a + c);
    let disc = sqrt(max(mid * mid - det, 0.0));
    let l1 = mid + disc;
    let l2 = max(mid - disc, 0.0);
    var v1 = vec2<f32>(b, l1 - a);
    if (dot(v1, v1) < 1e-12) {
        v1 = select(vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), a >= c);
    }
    v1 = normalize(v1);
    let v2 = vec2<f32>(-v1.y, v1.x);
    // 2.5 sigma (alpha there is 4 % of the centre); sub-pixel splats are dropped (their
    // contribution is below the 0.3 px low-pass anyway)
    let e1 = min(2.5 * sqrt(l1), max_r);
    let e2 = min(2.5 * sqrt(l2), max_r);
    if (e1 < 0.6) {
        o.pos = vec4<f32>(0.0, 0.0, 0.0, 0.0);
        return o;
    }
    let cx = select(-1.0, 1.0, (corner & 1u) != 0u);
    let cy = select(-1.0, 1.0, (corner & 2u) != 0u);
    let off = v1 * (cx * e1) + v2 * (cy * e2);
    o.d = off;
    o.pos = vec4<f32>(clip.xy + off / half_px * clip.w, clip.z, clip.w);
    o.dist = length(rel);
    return o;
}

@vertex
fn vs_splat(s: SIn, @builtin(vertex_index) vi: u32) -> SOut {
    let rel = pc.origin.xyz + s.pos;
    var o = splat_project(s, rel, g.viewproj, g.screen.xy * 0.5, vi, 2048.0);
    let l = g.sun.xyz;
    let sun = s.d0.x * max(l.x, 0.0) + s.d0.y * max(-l.x, 0.0) + s.d0.z * max(l.y, 0.0) + s.d0.w * max(-l.y, 0.0) + s.d1.x * max(l.z, 0.0) + s.d1.y * max(-l.z, 0.0);
    let amb = s.d0.x * ambient(vec3<f32>(1.0, 0.0, 0.0)) + s.d0.y * ambient(vec3<f32>(-1.0, 0.0, 0.0)) + s.d0.z * ambient(vec3<f32>(0.0, 1.0, 0.0)) + s.d0.w * ambient(vec3<f32>(0.0, -1.0, 0.0)) + s.d1.x * ambient(vec3<f32>(0.0, 0.0, 1.0)) + s.d1.y * ambient(vec3<f32>(0.0, 0.0, -1.0));
    var sh = 1.0;
    if (sun > 0.0 && o.pos.w > 0.0) {
        sh = shadow_point(rel, l);
    }
    let albedo = debug_tint(s.col.rgb);
    let c = albedo * (g.sun_color.rgb * g.sun_color.w * sun * sh + amb);
    o.color = vec4<f32>(apply_fog(c, rel), s.col.a);
    return o;
}

fn splat_alpha(i: SOut) -> f32 {
    let q = i.conic.x * i.d.x * i.d.x + 2.0 * i.conic.y * i.d.x * i.d.y + i.conic.z * i.d.y * i.d.y;
    return i.color.a * exp(-0.5 * q);
}

@fragment
fn fs_splat(i: SOut) -> OitOut {
    if (!fade_keep(i.pos.xy)) {
        discard;
    }
    let a = min(splat_alpha(i), 0.99);
    if (a < 1.0 / 255.0) {
        discard;
    }
    let w = clamp(a * 10.0 / (1e-5 + pow(i.dist / 10.0, 2.0) + pow(i.dist / 400.0, 6.0)), 1e-2, 3e3);
    var o: OitOut;
    o.accum = vec4<f32>(i.color.rgb * a, a) * w;
    o.reveal = vec4<f32>(a);
    return o;
}

// splats in the shadow maps: orthographic projection, alpha-tested at 0.35
@vertex
fn vs_splat_shadow(s: SIn, @builtin(vertex_index) vi: u32) -> SOut {
    let rel = pc.origin.xyz + s.pos;
    var o = splat_project(s, rel, g.shadow[u32(pc.info.z)], vec2<f32>(g.misc.x * 0.5), vi, 256.0);
    o.color = vec4<f32>(0.0, 0.0, 0.0, s.col.a);
    return o;
}

@fragment
fn fs_splat_shadow(i: SOut) {
    if (!fade_keep(i.pos.xy) || splat_alpha(i) < 0.35) {
        discard;
    }
}
