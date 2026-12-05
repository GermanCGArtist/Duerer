// Dürer viewer, screen passes: SSAO (half res) + blur, composite (ambient * AO, sky, fog),
// OIT resolve, bloom down/up chain, tone mapping. Globals/sky/fog come from common.wgsl.

struct FOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_full(@builtin(vertex_index) i: u32) -> FOut {
    let x = f32((i << 1u) & 2u);
    let y = f32(i & 2u);
    var o: FOut;
    o.pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    o.uv = vec2<f32>(x, y);
    return o;
}

@group(1) @binding(0) var depth_tex: texture_depth_2d;

fn rel_at(px: vec2<i32>) -> vec4<f32> {
    let d = textureLoad(depth_tex, px, 0);
    let uv = (vec2<f32>(px) + 0.5) * g.screen.zw;
    let h = g.inv_viewproj * vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, d, 1.0);
    return vec4<f32>(h.xyz / h.w, d);
}

fn view_z(d: f32) -> f32 {
    return NEAR / max(d, 1e-9);
}

// ---- SSAO at half resolution ----
@fragment
fn fs_ssao(i: FOut) -> @location(0) vec4<f32> {
    let dims = vec2<i32>(textureDimensions(depth_tex));
    let c = min(vec2<i32>(i.pos.xy) * 2, dims - 2);
    let p4 = rel_at(c);
    if (p4.w <= 0.0) {
        return vec4<f32>(1.0);
    }
    let p = p4.xyz;
    let dist = length(p);
    if (dist > 160.0) {
        return vec4<f32>(1.0);
    }
    // normal from depth, snapped to the dominant axis (block faces are axis-aligned)
    let px1 = rel_at(c + vec2<i32>(1, 0)).xyz - p;
    let px0 = p - rel_at(c - vec2<i32>(1, 0)).xyz;
    let py1 = rel_at(c + vec2<i32>(0, 1)).xyz - p;
    let py0 = p - rel_at(c - vec2<i32>(0, 1)).xyz;
    let dx = select(px1, px0, dot(px0, px0) < dot(px1, px1));
    let dy = select(py1, py0, dot(py0, py0) < dot(py1, py1));
    var n = normalize(cross(dy, dx));
    if (dot(n, p) > 0.0) {
        n = -n;
    }
    let an = abs(n);
    if (an.x > an.y && an.x > an.z) {
        n = vec3<f32>(sign(n.x), 0.0, 0.0);
    } else if (an.y > an.z) {
        n = vec3<f32>(0.0, sign(n.y), 0.0);
    } else {
        n = vec3<f32>(0.0, 0.0, sign(n.z));
    }
    let up = select(vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(1.0, 0.0, 0.0), abs(n.y) > 0.9);
    let t = normalize(cross(up, n));
    let b = cross(n, t);
    let rot = ign(i.pos.xy) * 6.2831853;
    let rnd = ign(i.pos.xy + vec2<f32>(37.0, 11.0));
    let R = g.fog.y;
    let zc = (g.viewproj * vec4<f32>(p, 1.0)).w;
    let N = 8;
    var occ = 0.0;
    for (var k = 0; k < N; k++) {
        let fi = (f32(k) + 0.5) / f32(N);
        let u = fract(fi + rnd);
        let phi = f32(k) * 2.3999632 + rot;
        let rad = sqrt(u);
        let dir = t * (cos(phi) * rad) + b * (sin(phi) * rad) + n * sqrt(1.0 - u);
        let s = p + n * 0.02 + dir * (R * mix(0.2, 1.0, fi * fi));
        let cs = g.viewproj * vec4<f32>(s, 1.0);
        if (cs.w <= NEAR) {
            continue;
        }
        let suv = vec2<f32>(cs.x / cs.w * 0.5 + 0.5, 0.5 - cs.y / cs.w * 0.5);
        if (any(suv <= vec2<f32>(0.0)) || any(suv >= vec2<f32>(1.0))) {
            continue;
        }
        let sd = textureLoad(depth_tex, vec2<i32>(suv * vec2<f32>(dims)), 0);
        let sz = view_z(sd);
        if (sz < cs.w - 0.02) {
            occ += smoothstep(0.0, 1.0, R / abs(zc - sz));
        }
    }
    var ao = 1.0 - occ / f32(N);
    ao = mix(ao, 1.0, smoothstep(80.0, 160.0, dist));
    return vec4<f32>(ao);
}

@group(1) @binding(1) var ao_in: texture_2d<f32>;

// depth-aware 4x4 blur of the half-res AO (removes the per-pixel rotation noise)
@fragment
fn fs_ao_blur(i: FOut) -> @location(0) vec4<f32> {
    let c = vec2<i32>(i.pos.xy);
    let dims = vec2<i32>(textureDimensions(ao_in));
    let zc = view_z(textureLoad(depth_tex, c * 2, 0));
    var sum = 0.0;
    var wsum = 0.0;
    for (var y = -2; y <= 1; y++) {
        for (var x = -2; x <= 1; x++) {
            let q = clamp(c + vec2<i32>(x, y), vec2<i32>(0), dims - 1);
            let z = view_z(textureLoad(depth_tex, q * 2, 0));
            let w = exp(-abs(z - zc) / (0.03 * zc + 0.05));
            sum += textureLoad(ao_in, q, 0).r * w;
            wsum += w;
        }
    }
    return vec4<f32>(sum / max(wsum, 1e-4));
}

// ---- composite (deferred lighting): sun * shadow + ambient * AO + PBR GGX + emission, sky, fog ----
@group(1) @binding(2) var albedo_tex: texture_2d<f32>;
@group(1) @binding(3) var normal_tex: texture_2d<f32>;
@group(1) @binding(4) var lin: sampler;
@group(1) @binding(9) var emis_tex: texture_2d<f32>;
@group(1) @binding(10) var orm_tex: texture_2d<f32>;

const PI: f32 = 3.14159265;

fn fresnel_schlick(cos_theta: f32, f0: vec3<f32>) -> vec3<f32> {
    return f0 + (1.0 - f0) * pow(clamp(1.0 - cos_theta, 0.0, 1.0), 5.0);
}

fn fresnel_schlick_roughness(cos_theta: f32, f0: vec3<f32>, roughness: f32) -> vec3<f32> {
    return f0 + (max(vec3<f32>(1.0 - roughness), f0) - f0) * pow(clamp(1.0 - cos_theta, 0.0, 1.0), 5.0);
}

@fragment
fn fs_composite(i: FOut) -> @location(0) vec4<f32> {
    let c = vec2<i32>(i.pos.xy);
    let p = rel_at(c);
    if (p.w <= 0.0) {
        let h = g.inv_viewproj * vec4<f32>(i.uv.x * 2.0 - 1.0, 1.0 - i.uv.y * 2.0, 1.0, 1.0);
        return vec4<f32>(sky(normalize(h.xyz / h.w)), 1.0);
    }
    let albedo = textureLoad(albedo_tex, c, 0).rgb;
    let n = normalize(textureLoad(normal_tex, c, 0).xyz * 2.0 - 1.0);
    let orm = textureLoad(orm_tex, c, 0);
    let ssao = mix(1.0, textureSampleLevel(ao_in, lin, i.uv, 0.0).r, g.misc.w);
    let ao = ssao * orm.r;
    let ndl = max(dot(n, g.sun.xyz), 0.0);
    var sh = 0.0;
    if (ndl > 0.0) {
        sh = shadow_at(p.xyz, n);
    }
    let emis = textureLoad(emis_tex, c, 0).rgb;
    var col: vec3<f32>;
    if (g.params.z > 0.5 && orm.a >= 0.5) {
        let roughness = clamp(orm.g, 0.04, 1.0);
        let metallic = clamp(orm.b, 0.0, 1.0);
        let v = normalize(-p.xyz);
        let l = g.sun.xyz;
        let h = normalize(v + l);
        let ndv = max(dot(n, v), 1e-4);
        let ndh = max(dot(n, h), 0.0);
        let vdh = max(dot(v, h), 0.0);
        let f0 = mix(vec3<f32>(0.04), albedo, metallic);

        let a = roughness * roughness;
        let a2 = a * a;
        let denom = ndh * ndh * (a2 - 1.0) + 1.0;
        let d_ggx = a2 / max(PI * denom * denom, 1e-5);
        let k = (roughness + 1.0);
        let k_dir = (k * k) * 0.125;
        let g1_v = ndv / (ndv * (1.0 - k_dir) + k_dir);
        let g1_l = max(ndl, 1e-4) / (max(ndl, 1e-4) * (1.0 - k_dir) + k_dir);
        let g_vis = g1_v * g1_l;
        let f_sun = fresnel_schlick(vdh, f0);
        let spec_sun = min((d_ggx * g_vis * f_sun) / max(4.0 * ndv * max(ndl, 1e-4), 1e-4), vec3<f32>(32.0));
        let kd = (vec3<f32>(1.0) - f_sun) * (1.0 - metallic);
        let direct = (kd * albedo + spec_sun * PI * 0.35) * g.sun_color.rgb * g.sun_color.w * ndl * sh;

        let f_env = fresnel_schlick_roughness(ndv, f0, roughness);
        let kd_env = (1.0 - f_env) * (1.0 - metallic);
        let refl_dir = reflect(-v, n);
        let sky_refl = fog_color(vec3<f32>(refl_dir.x, max(refl_dir.y, -0.25), refl_dir.z));
        let smoothness = (1.0 - roughness) * (1.0 - roughness);
        let env_light = mix(ambient(n), sky_refl * (0.45 + 0.55 * max(refl_dir.y, 0.0)), smoothness);
        let ibl = (kd_env * albedo * ambient(n) + f_env * env_light) * ao;
        col = direct + ibl + emis;
    } else {
        col = albedo * (g.sun_color.rgb * g.sun_color.w * ndl * sh + ambient(n) * ao) + emis;
    }
    return vec4<f32>(apply_fog(col, p.xyz), 1.0);
}

// ---- OIT resolve: blended over the composite ----
@group(1) @binding(5) var accum_tex: texture_2d<f32>;
@group(1) @binding(6) var reveal_tex: texture_2d<f32>;

@fragment
fn fs_oit_resolve(i: FOut) -> @location(0) vec4<f32> {
    let c = vec2<i32>(i.pos.xy);
    let r = textureLoad(reveal_tex, c, 0).r;
    if (r >= 0.9999) {
        discard;
    }
    let a = textureLoad(accum_tex, c, 0);
    return vec4<f32>(a.rgb / max(a.a, 1e-5), 1.0 - r);
}

// ---- bloom ----
@group(1) @binding(7) var src_tex: texture_2d<f32>;

fn tap(uv: vec2<f32>) -> vec3<f32> {
    let c = textureSampleLevel(src_tex, lin, uv, 0.0).rgb;
    let l = max(max(c.r, c.g), c.b);
    return c * min(1.0, 24.0 / max(l, 1e-4)); // tame the sun disk / fireflies
}

// 13-tap downsample (Jimenez 2014)
@fragment
fn fs_bloom_down(i: FOut) -> @location(0) vec4<f32> {
    let t = 1.0 / vec2<f32>(textureDimensions(src_tex));
    let uv = i.uv;
    let a = tap(uv + t * vec2<f32>(-2.0, -2.0));
    let b = tap(uv + t * vec2<f32>(0.0, -2.0));
    let c = tap(uv + t * vec2<f32>(2.0, -2.0));
    let d = tap(uv + t * vec2<f32>(-2.0, 0.0));
    let e = tap(uv);
    let f = tap(uv + t * vec2<f32>(2.0, 0.0));
    let gg = tap(uv + t * vec2<f32>(-2.0, 2.0));
    let h = tap(uv + t * vec2<f32>(0.0, 2.0));
    let ii = tap(uv + t * vec2<f32>(2.0, 2.0));
    let j = tap(uv + t * vec2<f32>(-1.0, -1.0));
    let k = tap(uv + t * vec2<f32>(1.0, -1.0));
    let l = tap(uv + t * vec2<f32>(-1.0, 1.0));
    let m = tap(uv + t * vec2<f32>(1.0, 1.0));
    var o = e * 0.125 + (a + c + gg + ii) * 0.03125 + (b + d + f + h) * 0.0625 + (j + k + l + m) * 0.125;
    return vec4<f32>(o, 1.0);
}

// 3x3 tent upsample, added onto the next larger level
@fragment
fn fs_bloom_up(i: FOut) -> @location(0) vec4<f32> {
    let t = 1.0 / vec2<f32>(textureDimensions(src_tex));
    let uv = i.uv;
    var o = textureSampleLevel(src_tex, lin, uv, 0.0).rgb * 4.0;
    o += (textureSampleLevel(src_tex, lin, uv + t * vec2<f32>(-1.0, 0.0), 0.0).rgb + textureSampleLevel(src_tex, lin, uv + t * vec2<f32>(1.0, 0.0), 0.0).rgb + textureSampleLevel(src_tex, lin, uv + t * vec2<f32>(0.0, -1.0), 0.0).rgb + textureSampleLevel(src_tex, lin, uv + t * vec2<f32>(0.0, 1.0), 0.0).rgb) * 2.0;
    o += textureSampleLevel(src_tex, lin, uv + t * vec2<f32>(-1.0, -1.0), 0.0).rgb + textureSampleLevel(src_tex, lin, uv + t * vec2<f32>(1.0, -1.0), 0.0).rgb + textureSampleLevel(src_tex, lin, uv + t * vec2<f32>(-1.0, 1.0), 0.0).rgb + textureSampleLevel(src_tex, lin, uv + t * vec2<f32>(1.0, 1.0), 0.0).rgb;
    return vec4<f32>(o / 16.0, 1.0);
}

// ---- tone mapping (ACES fit, Narkowicz 2015) ----
@group(1) @binding(8) var hdr_tex: texture_2d<f32>;

@fragment
fn fs_tonemap(i: FOut) -> @location(0) vec4<f32> {
    let c = vec2<i32>(i.pos.xy);
    var x = textureLoad(hdr_tex, c, 0).rgb;
    x += textureSampleLevel(src_tex, lin, i.uv, 0.0).rgb * g.misc.z;
    x *= g.misc.y;
    let y = clamp((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14), vec3<f32>(0.0), vec3<f32>(1.0));
    // dither against banding (output is 8-bit sRGB)
    let n = (ign(i.pos.xy) - 0.5) / 255.0;
    return vec4<f32>(y + n, 1.0);
}
